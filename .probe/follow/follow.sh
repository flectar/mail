#!/bin/bash
# follow.sh: the app that other machines built, put together as Xcode does it, on a normal and a small iPhone and an
# iPad in the simulator, with the tests of Edit.swift, Compose.swift, Top.swift and Follow.swift. PART is a part of
# them, "edit", "follow", "rise", "small", "pad" or "duo".
set -u
# Only these tests can move the hinge of a folding iPhone.
[ "${PART:-}" != duo ] || export DEVELOPER_DIR=/Applications/Xcode_27.3.app/Contents/Developer
here="$(cd "$(dirname "$0")" && pwd)"; root="$PWD"
out="$root/out"; mkdir -p "$out"; chmod 777 "$out"
newest() {
  # The newest kind of a device and the newest system that runs on it.
  type=$(xcrun simctl list devicetypes | sed -nE "s/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.$1)\)\$/\1/p" | tail -1)
  runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and x["version"].startswith(os.environ.get("SYSTEM", "")) and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
  [ -n "$type" ] && [ -n "$runtime" ]
}
devices=()
for wanted in 'normal:iPhone-1[67]' 'small:iPhone-SE-3rd-generation' 'pad:iPad-Pro-13-inch[^)]*' 'duo:iPhone-Duo'; do
  case "${PART:-}:$wanted" in :* | edit:normal:* | follow:normal:* | rise:normal:* | turned*:normal:* | small:small:* | pad:pad:* | duo:duo:*) ;; *) continue ;; esac
  if newest "${wanted#*:}"; then
    mkdir -p "$out/${wanted%%:*}"; chmod 777 "$out/${wanted%%:*}"
    echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/${wanted%%:*}/machine.txt"
    devices+=("${wanted%%:*}:$(xcrun simctl create "${wanted%%:*}" "$type" "$runtime")")
  else echo "no device for $wanted"; fi
done
[ "${#devices[@]}" -gt 0 ] || exit 1
first="${devices[0]#*:}"; xcrun simctl boot "$first" &
archive="$RUNNER_TEMP/xcodegen.zip"
curl --fail --location --silent --show-error --retry 6 --retry-all-errors https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -q "$archive" -d "$RUNNER_TEMP"; generate="$RUNNER_TEMP/xcodegen/bin/xcodegen"
swiftc -O -swift-version 5 -suppress-warnings "$here/ocr.swift" -o "$RUNNER_TEMP/ocr" || exit 1
swiftc -O -swift-version 5 -suppress-warnings "$here/film.swift" -o "$RUNNER_TEMP/film" || exit 1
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
# iOS asks what an app was built with before it gives it the whole screen of a folding iPhone.
if [ "${PART:-}" = duo ]; then
  sdk=$(xcrun vtool -show-build "$app/FlectarMail" | awk '$1 == "sdk" { print $2; exit }'); echo "the program was built with the SDK $sdk"
  plutil -replace DTSDKName -string "iphonesimulator$sdk" "$app/Info.plist"; plutil -replace DTPlatformVersion -string "$sdk" "$app/Info.plist"
fi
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
# The same mail with a list in its newest message, for EditTests/test6Copied, and with a letter that is longer than an
# iPad's screen, for PadTopTests.
cp "$root/seeds/system.db" "$root/seeds/packing.db"; cp "$root/seeds/system.db" "$root/seeds/long.db"
python3 -I - "$root/seeds" <<'PY'
import html, re, sqlite3, sys
page = """<html><head><meta charset="utf-8"></head><body style="font:16px/1.5 sans-serif"><h2>Packing list</h2>
<p>Please bring <b>warm blankets</b> and the <a href="https://example.com">paper map</a>.</p>
<ol start="2"><li>Pack the tent</li><li>Lock the door</li></ol><p><b>In the car</b></p>
<ul><li>Water bottle</li><li>Torch light<ul><li>and batteries</li></ul></li></ul>
<table cellpadding="4"><tr><th>Cooking</th><th>Details</th></tr><tr><td>Gas stove</td><td>two rings</td></tr></table></body></html>"""
letter = '<html><head><meta charset="utf-8"></head><body style="font:16px/1.5 sans-serif"><h2>A long letter</h2>\n' + "".join(f"<p>Line {n} of a letter that is here to be scrolled.</p>\n" for n in range(1, 121)) + "</body></html>"
for name, subject, snippet, page in (("packing", "Packing list", "Please bring", page), ("long", "A long letter", "Line 1", letter)):
    plain = html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"</(p|li|h2|tr)>", "\n", page))).strip() + "\n"
    con = sqlite3.connect(f"{sys.argv[1]}/{name}.db")
    message, thread = con.execute("SELECT id, thread_id FROM messages WHERE folder_id = (SELECT id FROM folders WHERE role = 'inbox') ORDER BY date DESC LIMIT 1").fetchone()
    con.execute("UPDATE messages SET subject = ?, snippet = ?, list_unsubscribe = NULL, list_unsubscribe_post = NULL, list_id = NULL, is_automated = 0, has_attachments = 0, size = ? WHERE id = ?", (subject, snippet, len(page), message))
    con.execute("UPDATE message_bodies SET text_body = ?, html_body = ? WHERE message_id = ?", (plain, page, message))
    con.execute("UPDATE threads SET subject_norm = ?, snippet = ?, message_count = 1 WHERE id = ?", (subject.lower(), snippet, thread))
    con.execute("DELETE FROM attachments WHERE message_id = ?", (message,))
    con.commit(); print(name, con.execute("PRAGMA integrity_check").fetchone()); con.close()
PY
chmod -R a+rwX "$root/seeds"
cd "$here" && "$generate" generate --quiet || exit 1
xcodebuild build-for-testing -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$first" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -20

# Answers what a test asks for: a setting of the device, a film, or where a text stands on the screen.
films="$RUNNER_TEMP/films"; mkdir -p "$films"
answer() { # answer DEVICE OUT
  local asked name camera="" text nth picture
  while sleep 0.2; do
    for asked in "$2"/ask-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/ask-}"; rm "$asked"
      xcrun simctl ui "$1" "${name%-*}" "${name##*-}" >> "$2/settings.txt" 2>&1; touch "$2/done"
    done
    # A film of the screen while a finger is on it.
    for asked in "$2"/film-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/film-}"; rm "$asked"; : > "$2/filming.txt"
      set -m; xcrun simctl io "$1" recordVideo --codec h264 --force "$films/$name.mp4" > "$2/filming.txt" 2>&1 & camera=$!; set +m
      for _ in $(seq 200); do grep -qi "recording started" "$2/filming.txt" && break; sleep 0.2; done
      touch "$2/films-$name"
    done
    for asked in "$2"/cut-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/cut-}"; rm "$asked"
      kill -INT "$camera"; wait "$camera"
      "$RUNNER_TEMP/film" "$films/$name.mp4" "$2/$name.png" >> "$2/settings.txt" 2>&1
      touch "$2/filmed-$name"
    done
    if [ -f "$2/find" ]; then
      { read -r text; read -r nth; read -r picture; read -r asked; } < "$2/find"; rm "$2/find"
      "$RUNNER_TEMP/ocr" "$2/$picture.png" "$text" "$nth" > "$2/found.part" 2>> "$2/ocr.txt"
      mv "$2/found.part" "$2/found-$asked"
    fi
  done
}
for one in "${devices[@]}"; do
  name="${one%%:*}"; device="${one#*:}"
  case "${PART:-}" in edit) tests=(EditTests) ;; follow) tests=(TopTests FollowTests) ;; rise) tests=(RiseTests) ;; turned*) tests=(TurnTests) ;; *) tests=(EditTests TopTests FollowTests) ;; esac
  # The other steps with text count on the room that a normal phone has.
  [ "$name" = small ] && tests=(FollowTests EditTests/test1Words EditTests/test3Formatted EditTests/test4Fields)
  [ "$name" = pad ] && tests=(PadTopTests PadFollowTests PadFingerTests)
  [ "$name" = duo ] && tests=(DuoTests)
  [ "$device" = "$first" ] || xcrun simctl boot "$device"
  xcrun simctl bootstatus "$device" -b | tail -1
  if [ "$name" = pad ] || [ "$name" = duo ]; then
    # A simulator has a keyboard plugged in unless it is told otherwise. An iPad shows only a bar for that one.
    mkdir -p "$out/$name"
    env -u IPHONEOS_DEPLOYMENT_TARGET xcrun --sdk macosx clang -target "$(uname -m)-apple-macos14" -fobjc-arc -framework Foundation "$here/unplug.m" -o "$RUNNER_TEMP/unplug" \
      && "$RUNNER_TEMP/unplug" "$device" "$(xcode-select -p)" 2>&1 | tee "$out/$name/unplug.txt"
  fi
  # The pictures of a folding iPhone are black for up to some minutes after its start.
  for _ in $(seq 24); do
    [ "$name" = duo ] || break
    xcrun simctl io "$device" screenshot "$out/$name/first.png" > /dev/null 2>&1
    [ "$(stat -f %z "$out/$name/first.png" 2> /dev/null || echo 0)" -lt 300000 ] || break
    sleep 10
  done
  # XCUITest can't fold or turn its simulator, nor tap it while it is open. pose.m and touch.m do it, as a test asks for it. It
  # can also ask for what the Mac sees of the inner screen.
  if [ "$name" = duo ]; then
    mkdir -p "$out/pose"; chmod 777 "$out/pose"
    xcrun --sdk iphonesimulator clang -target "$(uname -m)-apple-ios17.0-simulator" -fobjc-arc -framework Foundation "$here/pose.m" -o "$RUNNER_TEMP/pose" \
      && codesign --force --sign - "$RUNNER_TEMP/pose" \
      && env -u IPHONEOS_DEPLOYMENT_TARGET xcrun --sdk macosx clang -target "$(uname -m)-apple-macos14" -fobjc-arc -framework Foundation -framework CoreGraphics "$here/touch.m" -o "$RUNNER_TEMP/touch" || exit 1
    xcrun simctl spawn "$device" "$RUNNER_TEMP/pose" "$out/pose" > "$out/pose.txt" 2>&1 &
    "$RUNNER_TEMP/touch" "$device" "$(xcode-select -p)" "$out/pose" > "$out/touch.txt" 2>&1 &
    while sleep 0.1; do
      [ -s "$out/pose/shoot" ] || continue
      file=$(cat "$out/pose/shoot"); rm -f "$out/pose/shoot"
      xcrun simctl io "$device" screenshot --display=primary-1 "$file"; echo "picture $?" > "$out/pose/shot"
    done > /dev/null 2>&1 &
    sleep 5; cat "$out/touch.txt"; grep -q "touch: ready" "$out/touch.txt" || exit 1
  fi
  xcrun simctl install "$device" "$app" || continue
  export TEST_RUNNER_OUT="$out/$name" TEST_RUNNER_SEEDS="$root/seeds"
  TEST_RUNNER_DATA=$(xcrun simctl get_app_container "$device" com.flectar.mail data); export TEST_RUNNER_DATA
  answer "$device" "$out/$name" & answers=$!
  xcodebuild test-without-building -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" "${tests[@]/#/-only-testing:FollowTests/}" 2>&1 | tail -40
  if [ "$name" = normal ] && [ "${PART:-}" != follow ] && [ "${PART:-}" != rise ] && [[ "${PART:-}" != turned* ]]; then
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
  # Last, as the app's window stays as small as this leaves it.
  [ "$name" = pad ] && xcodebuild test-without-building -quiet -project Follow.xcodeproj -scheme Follow -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" -only-testing:FollowTests/PadWindowTests 2>&1 | tail -40
  kill "$answers"; xcrun simctl shutdown "$device"
  rm -f "$out/$name"/{done,find,finding.png,filming.txt,found.part,found-*,films-*,filmed-*}
  # Above the keyboard, five pictures of each second.
  for film in "$films"/*.mp4; do
    [ -f "$film" ] || continue
    of="$out/$name/film-of-$(basename "$film" .mp4)"; mkdir -p "$of"
    case "$film" in
      # The whole screen, as the keyboard comes.
      */y*.mp4) "$RUNNER_TEMP/film" "$film" "$of" 0.05 0 0 1 1 && rm "$film" ;;
      *) "$RUNNER_TEMP/film" "$film" "$of" 0.2 0 0.05 1 0.57 && rm "$film" ;;
    esac
  done
  echo "=== $name"; cat "$out/$name/log.txt"
done
cp ~/Library/Logs/DiagnosticReports/*.ips "$out/" 2>/dev/null
ls -la "$out"/*
