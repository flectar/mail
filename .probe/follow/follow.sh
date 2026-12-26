#!/bin/bash
# follow.sh: the app that other machines built, put together as Xcode does it, on a normal and a small iPhone and an
# iPad in the simulator, with the tests of Edit.swift, Compose.swift, Top.swift and Follow.swift. PART is a part of
# them, "edit", "follow", "small" or "pad".
set -u
here="$(cd "$(dirname "$0")" && pwd)"; root="$PWD"
out="$root/out"; mkdir -p "$out"; chmod 777 "$out"
newest() {
  # The newest kind of a device and the newest system that runs on it.
  type=$(xcrun simctl list devicetypes | sed -nE "s/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.$1)\)\$/\1/p" | tail -1)
  runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
  [ -n "$type" ] && [ -n "$runtime" ]
}
devices=()
for wanted in 'normal:iPhone-1[67]' 'small:iPhone-SE-3rd-generation' 'pad:iPad-Pro-13-inch[^)]*'; do
  case "${PART:-}:$wanted" in :* | edit:normal:* | follow:normal:* | small:small:* | pad:pad:*) ;; *) continue ;; esac
  if newest "${wanted#*:}"; then
    mkdir -p "$out/${wanted%%:*}"; chmod 777 "$out/${wanted%%:*}"
    echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/${wanted%%:*}/machine.txt"
    devices+=("${wanted%%:*}:$(xcrun simctl create "${wanted%%:*}" "$type" "$runtime")")
  else echo "no device for $wanted"; fi
done
[ "${#devices[@]}" -gt 0 ] || exit 1
first="${devices[0]#*:}"; xcrun simctl boot "$first" &
archive="$RUNNER_TEMP/xcodegen.zip"
curl --fail --location --silent --show-error https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -q "$archive" -d "$RUNNER_TEMP"; generate="$RUNNER_TEMP/xcodegen/bin/xcodegen"
swiftc -O -swift-version 5 -suppress-warnings "$here/ocr.swift" -o "$RUNNER_TEMP/ocr" || exit 1
export OCR_WAY="$RUNNER_TEMP/ocr-way"
"$RUNNER_TEMP/ocr" --test > "$out/ocr-test.txt" 2>&1 || {
  HOMEBREW_NO_AUTO_UPDATE=1 brew install --quiet tesseract > /dev/null 2>&1
  "$RUNNER_TEMP/ocr" --test > "$out/ocr-test.txt" 2>&1 || { cat "$out/ocr-test.txt"; exit 1; }
}
cat "$out/ocr-test.txt"

for part in program look; do tar -C built -xf "built/$part.tar"; done
# Stands in for cargo, which platform/ios/build-with-cargo.sh looks for in rustup's folder first.
mkdir -p "$HOME/.cargo/bin"; rm -f "$HOME/.cargo/bin/cargo"
cat > "$HOME/.cargo/bin/cargo" <<STUB
#!/bin/bash
mkdir -p "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug"
exec cp "$root/built/flectar-mail" "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug/flectar-mail"
STUB
chmod 755 "$HOME/.cargo/bin/cargo"
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)
"$generate" generate --quiet --spec platform/ios/project.yml || exit 1
xcodebuild build -quiet -project platform/ios/FlectarMail.xcodeproj -scheme FlectarMail -configuration Debug \
  -destination "id=$first" -derivedDataPath "$RUNNER_TEMP/app" ENABLE_DEBUG_DYLIB=NO CODE_SIGN_IDENTITY=- \
  MARKETING_VERSION="${version%%-*}" CURRENT_PROJECT_VERSION="$(python3 scripts/android-version-code.py "$version")" 2>&1 | tail -40
app="$RUNNER_TEMP/app/Build/Products/Debug-iphonesimulator/FlectarMail.app"
[ -f "$app/FlectarMail" ] || { echo "no app"; exit 1; }
rm -rf "$app/Frameworks/FlectarMailLook.framework"; cp -R built/FlectarMailLook.framework "$app/Frameworks/"
codesign --force --sign - "$app/Frameworks/FlectarMailLook.framework" && codesign --force --sign - "$app" && codesign --verify --deep --strict "$app" || exit 1

mkdir -p "$root/seeds"; gzip -dc "$here/bench.db.gz" > "$root/seeds/system.db"
python3 -I - "$root/seeds/system.db" <<'PY'
import json, sqlite3, sys
con = sqlite3.connect(sys.argv[1])
con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps({"undoSendSeconds": 10, "theme": "system"}),))
for name in "Apple Banana Cherry Damson Elder Fig Grape Hazel Iris Juniper Kiwi Lemon Mango Nectar Olive Pear".split():
    con.execute("INSERT INTO snippets (name, subject, body_text) VALUES (?, ?, 'Hello')", (name, "Subject"))
con.commit(); con.close()
PY
chmod -R a+rwX "$root/seeds"
cd "$here" && "$generate" generate --quiet || exit 1
xcodebuild build-for-testing -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$first" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -20

# Answers what a test asks for: a setting of the device, or where a text stands on the screen.
answer() { # answer DEVICE OUT
  while sleep 0.2; do
    for asked in "$2"/ask-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/ask-}"; rm "$asked"
      xcrun simctl ui "$1" "${name%-*}" "${name##*-}" >> "$2/settings.txt" 2>&1; touch "$2/done"
    done
    # A picture for later, while a finger rests on the screen.
    for asked in "$2"/snap-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/snap-}"; read -r after < "$asked"; rm "$asked"
      { sleep "$after"; xcrun simctl io "$1" screenshot "$2/$name.png" >> "$2/settings.txt" 2>&1; } &
    done
    if [ -f "$2/find" ]; then
      { read -r text; read -r nth; read -r picture; } < "$2/find"; rm "$2/find"
      "$RUNNER_TEMP/ocr" "$2/$picture.png" "$text" "$nth" > "$2/found.part" 2>> "$2/ocr.txt"
      mv "$2/found.part" "$2/found"
    fi
  done
}
for one in "${devices[@]}"; do
  name="${one%%:*}"; device="${one#*:}"
  case "${PART:-}" in edit) tests=(EditTests) ;; follow) tests=(TopTests FollowTests) ;; *) tests=(EditTests TopTests FollowTests) ;; esac
  [ "$name" = small ] && tests=(EditTests FollowTests)
  if [ "$name" = pad ]; then
    # A simulator has a keyboard plugged in unless its window says otherwise, and the key that hides the one on
    # the screen then only makes that one small.
    tests=(PadTopTests PadFollowTests)
    defaults write com.apple.iphonesimulator ConnectHardwareKeyboard -bool NO
    defaults write com.apple.iphonesimulator DevicePreferences -dict-add "$device" "<dict><key>ConnectHardwareKeyboard</key><false/></dict>"
    open -a "$(xcode-select -p)/Applications/Simulator.app" --args -CurrentDeviceUDID "$device"
  elif [ "$device" != "$first" ]; then xcrun simctl boot "$device"; fi
  xcrun simctl bootstatus "$device" -b | tail -1
  xcrun simctl install "$device" "$app" || continue
  export TEST_RUNNER_OUT="$out/$name" TEST_RUNNER_SEEDS="$root/seeds"
  TEST_RUNNER_DATA=$(xcrun simctl get_app_container "$device" com.flectar.mail data); export TEST_RUNNER_DATA
  answer "$device" "$out/$name" & answers=$!
  xcodebuild test-without-building -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" "${tests[@]/#/-only-testing:FollowTests/}" 2>&1 | tail -40
  if [ "$name" = normal ] && [ "${PART:-}" != follow ]; then
    # A word that is composed. The keyboard for it comes from the Settings app, and last, as iOS stays with it.
    mkdir -p "$out/keyboards"; chmod 777 "$out/keyboards"
    for try in 1 2; do
      TEST_RUNNER_OUT="$out/keyboards" TEST_RUNNER_ADD="Chinese, Simplified|Chinese (Simplified)|Simplified Chinese>Pinyin – QWERTY|Pinyin - QWERTY|Pinyin|QWERTY" \
        xcodebuild test-without-building -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" -only-testing:FollowTests/KeyboardTests/testAdd 2>&1 | tail -20
      xcrun simctl spawn "$device" defaults read -g AppleKeyboards > "$out/keyboards.txt" 2>&1
      command grep -q Pinyin "$out/keyboards.txt" && break
      echo "the keyboard isn't there after try $try"
    done
    xcodebuild test-without-building -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" -only-testing:FollowTests/ComposeTests 2>&1 | tail -40
    # ComposeTests/test3Hidden: what the app kept as it was hidden. With thin spaces the word wouldn't be found.
    if LC_ALL=C grep -rqaF nihaoma "$(xcrun simctl get_app_container "$device" com.flectar.mail data)"; then echo "OK the kept word is whole"; else echo "NO kept word, or one with thin spaces"; fi >> "$out/$name/log.txt"
  fi
  kill "$answers"; xcrun simctl shutdown "$device"
  rm -f "$out/$name"/{done,found,find,finding.png}
  echo "=== $name"; cat "$out/$name/log.txt"
done
cp ~/Library/Logs/DiagnosticReports/*.ips "$out/" 2>/dev/null
ls -la "$out"/*
