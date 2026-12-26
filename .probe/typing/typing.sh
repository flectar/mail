#!/bin/bash
# The test app in a simulator: the edit menu's gestures, and typing with the keyboards of several languages.
# lib/ holds the app's Rust half from the build job.
set -u
[ -n "${DEVELOPER_DIR:-}" ] || unset DEVELOPER_DIR
here="$(cd "$(dirname "$0")" && pwd)"; out="$PWD/out"; mkdir -p "$out"; chmod 777 "$out"
kind="${DEVICE:-iPhone-1[67]}"
type=$(xcrun simctl list devicetypes | sed -nE "s/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.$kind)\)\$/\1/p" | tail -1)
# SYSTEM names an iOS version, else it is the newest.
runtime=$(xcrun simctl list runtimes -j | TYPE="$type" SYSTEM="${SYSTEM:-}" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and x["version"].startswith(os.environ["SYSTEM"]) and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/machine.txt"

# The app first: a mistake in it ends the job in a minute.
case "$(uname -m)" in x86_64) target=x86_64-apple-ios; clang=x86_64 ;; *) target=aarch64-apple-ios-sim; clang=arm64 ;; esac
app="$RUNNER_TEMP/Typing.app"; mkdir -p "$app"
# shellcheck disable=SC2046
xcrun --sdk iphonesimulator clang -target "$clang-apple-ios17.0-simulator" -fobjc-arc -Wno-deprecated-declarations \
  "$here/app/src/native.m" "$here/Views.m" "lib/$target.a" -o "$app/typing" $(cat "lib/$target.flags") -framework UIKit -framework Foundation -framework QuartzCore || exit 1
cp "$here/app/Info.plist" "$app/"; codesign --force --sign - "$app" || exit 1

# Other languages' keyboards come from the Settings app (KeyboardTests): a list of them written here is never used.
device=$(xcrun simctl create typing "$type" "$runtime") || exit 1
python3 -I - "$HOME/Library/Developer/CoreSimulator/Devices/$device/data/Library/Preferences" <<'PY'
import os, plistlib, sys
folder = sys.argv[1]; os.makedirs(folder, exist_ok=True)
wanted = {
    "com.apple.keyboard.preferences.plist": {"DidShowContinuousPathIntroduction": True, "DidShowGestureKeyboardIntroduction": True, "UIKeyboardDidShowInternationalInfoIntroduction": True},
}
for name, keys in wanted.items():
    path = os.path.join(folder, name)
    all_keys = plistlib.load(open(path, "rb")) if os.path.exists(path) else {}
    all_keys.update(keys); plistlib.dump(all_keys, open(path, "wb"))
PY
defaults write com.apple.iphonesimulator ConnectHardwareKeyboard -bool NO
defaults write com.apple.iphonesimulator EnableKeyboardSync -bool NO
defaults write com.apple.iphonesimulator DevicePreferences -dict-add "$device" "<dict><key>ConnectHardwareKeyboard</key><false/></dict>"
xcrun simctl boot "$device" &

archive="$RUNNER_TEMP/xcodegen.zip"
curl --fail --location --silent --show-error https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -q "$archive" -d "$RUNNER_TEMP"
cd "$here" && "$RUNNER_TEMP/xcodegen/bin/xcodegen" generate --quiet || exit 1
xcodebuild build-for-testing -quiet -project Typing.xcodeproj -scheme Typing -destination "generic/platform=iOS Simulator" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -40
ls "$RUNNER_TEMP"/dd/Build/Products/*.xctestrun || exit 1

wait; xcrun simctl bootstatus "$device" -b | tail -1
xcrun simctl spawn "$device" defaults read -g AppleKeyboards > "$out/keyboards.txt" 2>&1
xcrun simctl install "$device" "$app" || exit 1
# What the app's main thread waits for whenever it stands still for longer than a second or two.
watch_pauses() { # FOLDER
  local beat="$1/beat" pid n=0
  while sleep 0.5; do
    [ -f "$beat" ] || continue
    [ $(($(date +%s) - $(stat -f %m "$beat"))) -ge 2 ] || continue
    pid=$(cat "$beat"); kill -0 "$pid" 2>/dev/null || continue
    n=$((n + 1)); [ "$n" -le 15 ] || return
    date -u +%T > "$1/pause-$n.txt"
    sample "$pid" 1 -mayDie -file "$RUNNER_TEMP/sample.txt" >> "$1/pause-$n.txt" 2>&1
    awk '/ Thread_/{on=/main-thread/} on' "$RUNNER_TEMP/sample.txt" | cut -c1-260 | head -150 >> "$1/pause-$n.txt"
    gzip -c "$RUNNER_TEMP/sample.txt" > "$1/pause-$n.gz"; rm -f "$RUNNER_TEMP/sample.txt"
  done
}
run() { # FOLDER WHO TEST...
  mkdir -p "$out/$1"; chmod 777 "$out/$1"; local name="$1" to="$out/$1" who="$2" only=() try begun; shift 2
  for t in "$@"; do only+=("-only-testing:TypingTests/$t"); done
  watch_pauses "$to" & local watcher=$!
  # The tests only write down what they see. One that fails has lost the app or the simulator, as on a busy Mac.
  for try in 1 2; do
    begun=$SECONDS; rm -rf "$RUNNER_TEMP/$name.xcresult"
    TEST_RUNNER_OUT="$to" TEST_RUNNER_WHO="$who" xcodebuild test-without-building -quiet -project Typing.xcodeproj -scheme Typing -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" -resultBundlePath "$RUNNER_TEMP/$name.xcresult" "${only[@]}" > "$to/xcodebuild.txt" 2>&1 && [ -s "$to/log.txt" ] && break
    xcrun xcresulttool get test-results summary --path "$RUNNER_TEMP/$name.xcresult" --compact > "$to/failed.json" 2>&1; head -c 1500 "$to/failed.json"; echo
    if [ "$try" = 2 ] || [ $((SECONDS - begun)) -ge 600 ]; then break; fi
    mkdir "$to/first"; find "$to" -maxdepth 1 -type f -exec mv {} "$to/first/" \;
  done
  kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null
  tail -5 "$to/xcodebuild.txt"; echo "=== $to, $((SECONDS / 60)) minutes"
}
for part in ${PARTS:-ours typing}; do
  case "$part" in
    ours) run menu-ours ours MenuTests ;;
    theirs) run menu-theirs theirs MenuTests ;;
    handles) run menu-theirs theirs MenuTests/testHandles MenuTests/testRich ;;
    # glass-NAME logs what is in the magnifying glass, with our calls made in the way of that name.
    film-*|filmnear-*|filmdown-*|glass-*)
      mkdir -p "$out/$part"; movie="$RUNNER_TEMP/$part.mp4"
      every=0.1 who="${part#*-}"; case "$part" in filmnear-*) film=testFilmNear ;; filmdown-*) film=testCarryDown every=0.2 ;; glass-*) film=testGlassFilm ;; *) film=testFilm ;; esac
      case "$part" in glass-theirs) export TEST_RUNNER_GLASS=look ;; glass-*) export TEST_RUNNER_GLASS="$who"; who=ours ;; esac
      set -m; xcrun simctl io "$device" recordVideo --codec h264 --force "$movie" & camera=$!; set +m
      sleep 2
      run "$part" "$who" "MenuTests/$film"; unset TEST_RUNNER_GLASS
      kill -INT "$camera"; wait "$camera"
      ls -la "$movie"; [ -x "$RUNNER_TEMP/film" ] || xcrun --sdk macosx swiftc -suppress-warnings "$here/film.swift" -o "$RUNNER_TEMP/film"
      "$RUNNER_TEMP/film" "$movie" "$out/$part" "$every" 0 0.06 1 0.45
      ;;
    questions) run typing - TypingTests/testF1Questions ;;
    walk) run walk - TypingTests/testF2Lines; cat "$out/walk/lines/walk.txt" ;;
    sweeps-*) run "$part" "${part#sweeps-}" MenuTests/testSweepLine MenuTests/testSweepMixed MenuTests/testNear MenuTests/testSelected MenuTests/testSecretTaps MenuTests/testDown ;;
    signs-*) run "$part" "${part#signs-}" MenuTests/testSigns MenuTests/testReach MenuTests/testReachDown ;;
    carry-*) run "$part" "${part#carry-}" MenuTests/testCarry ;;
    down-*) run "$part" "${part#down-}" MenuTests/testCarryDown ;;
    # Each of our notices to the keyboard is logged with EDITS, and Apple's with the test's own CHOICE.
    often-*) [ "$part" != often-ours ] || export TEST_RUNNER_EDITS=1; run "$part" "${part#often-}" MenuTests/testOften; unset TEST_RUNNER_EDITS ;;
    # The cursor along with a finger, and more than taps while something is composed.
    cursor-*) run "$part" "${part#cursor-}" MenuTests/testAlongCursor ;;
    # "inside-apples" does them in Apple's own field alone.
    inside-words | inside-apples)
      [ "$part" = inside-words ] || export TEST_RUNNER_ONLY=native
      run "$part" - TypingTests/testI1Taps TypingTests/testI2Hold TypingTests/testI3Drag TypingTests/testI4Into TypingTests/testI5Romaji TypingTests/testI6Typed TypingTests/testI7Left TypingTests/testI8LeftPinyin
      unset TEST_RUNNER_ONLY
      ;;
    # Fingers farther away from what is composed. "far-apples" does them in Apple's own field alone.
    far-words | far-apples)
      [ "$part" = far-words ] || export TEST_RUNNER_ONLY=native
      run "$part" - TypingTests/testJ1Behind TypingTests/testJ2Above TypingTests/testJ3More
      unset TEST_RUNNER_ONLY
      ;;
    # What has the keyboard finish a word that is still being composed.
    finish) run "$part" - TypingTests/testK1Finish ;;
    # A field with more lines than it has room for, Apple's alone.
    scroll-apples) export TEST_RUNNER_ONLY=native; run "$part" - TypingTests/testJ4Scroll; unset TEST_RUNNER_ONLY ;;
    along-*) [ "$part" != along-ours ] || export TEST_RUNNER_EDITS=1; run "$part" "${part#along-}" MenuTests/testAlong; unset TEST_RUNNER_EDITS ;;
    # Taps on a word that was corrected. "bubble-told-…" tells our field's keyboard of a change once more.
    bubble-theirs) export TEST_RUNNER_CHOICE=1; run "$part" theirs MenuTests/testBubble; unset TEST_RUNNER_CHOICE ;;
    bubble-*)
      export TEST_RUNNER_CHOICE=1 TEST_RUNNER_EDITS=1; case "$part" in *-told-*) export TEST_RUNNER_TOLD="${part##*-}" ;; esac
      run "$part" ours MenuTests/testBubble; unset TEST_RUNNER_CHOICE TEST_RUNNER_EDITS TEST_RUNNER_TOLD
      ;;
    edits) export TEST_RUNNER_EDITS=1; run edits ours MenuTests/testWords MenuTests/testHandles; unset TEST_RUNNER_EDITS ;;
    edits-before) export TEST_RUNNER_EDITS=1 TEST_RUNNER_BEFORE=1; run edits-before ours MenuTests/testWords MenuTests/testHandles MenuTests/testCommit; unset TEST_RUNNER_EDITS TEST_RUNNER_BEFORE ;;
    commit-ours) export TEST_RUNNER_EDITS=1; run commit-ours ours MenuTests/testCommit; unset TEST_RUNNER_EDITS ;;
    commit-theirs) run commit-theirs theirs MenuTests/testCommit ;;
    choice-told-*)
      export TEST_RUNNER_CHOICE=1 TEST_RUNNER_EDITS=1 TEST_RUNNER_TOLD="${part##*-}"
      run "$part" ours MenuTests/testChoice MenuTests/testCommit; unset TEST_RUNNER_CHOICE TEST_RUNNER_EDITS TEST_RUNNER_TOLD
      ;;
    choice-*) export TEST_RUNNER_CHOICE=1; [ "$part" != choice-ours ] || export TEST_RUNNER_EDITS=1; run "$part" "${part#choice-}" MenuTests/testChoice; unset TEST_RUNNER_CHOICE TEST_RUNNER_EDITS ;;
    inside-ours) export TEST_RUNNER_EDITS=1; run inside-ours ours MenuTests/testInside; unset TEST_RUNNER_EDITS ;;
    inside-theirs) run inside-theirs theirs MenuTests/testInside ;;
    places) run places ours MenuTests/testPlaces ;;
    long-*) run "$part" "${part#long-}" MenuTests/testLongMenu ;;
    keyboards)
      # In the order of the list, which starts over each time.
      export TEST_RUNNER_ADD="Korean>2-Set|Standard;Chinese, Simplified|Chinese (Simplified)|Simplified Chinese>Pinyin – QWERTY|Pinyin - QWERTY|Pinyin|QWERTY;Japanese>Romaji|QWERTY>Kana|10 Key;Chinese, Traditional|Chinese (Traditional)|Traditional Chinese>Zhuyin – Standard|Zhuyin - Standard|Zhuyin|Standard;Thai;Hebrew;Arabic;Vietnamese>Telex|Simple Telex|Standard|QWERTY"
      run keyboards - KeyboardTests/testAdd
      xcrun simctl spawn "$device" defaults read -g AppleKeyboards > "$out/keyboards.txt" 2>&1; cat "$out/keyboards.txt"
      ;;
    # What becomes of a word that is only half composed when a finger lands elsewhere.
    cuts) run cuts - TypingTests/testG1PinyinStart TypingTests/testG2PinyinInside TypingTests/testG3PinyinBeside TypingTests/testG4PinyinReturn TypingTests/testG5ZhuyinStart TypingTests/testG6ZhuyinField TypingTests/testG7KanaStart TypingTests/testG8KanaField TypingTests/testG9RomajiStart TypingTests/testGARomajiField TypingTests/testGCRomajiInside TypingTests/testGBKoreanStart TypingTests/testH1Drawn TypingTests/testC2Switch TypingTests/testE1Korean TypingTests/testC1Pinyin TypingTests/testE5Vietnamese ;;
    languages) run typing - TypingTests/testE1Korean TypingTests/testC1Pinyin TypingTests/testC2Switch TypingTests/testC3Zhuyin TypingTests/testD1Kana TypingTests/testD2Romaji TypingTests/testE2Thai TypingTests/testE3Arabic TypingTests/testE4Hebrew TypingTests/testE5Vietnamese ;;
    typing) run typing - TypingTests ;;
    *) run typing - "TypingTests/$part" ;;
  esac
done
xcrun simctl shutdown "$device"
find ~/Library/Logs/DiagnosticReports -name '*.ips' -exec cp {} "$out/" \; 2>/dev/null
for log in "$out"/*/log.txt; do echo "=== $log"; cat "$log"; done
