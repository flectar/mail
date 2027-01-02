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
echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee -a "$out/machine.txt"

# The app first: a mistake in it ends the job in a minute.
case "$(uname -m)" in x86_64) target=x86_64-apple-ios; clang=x86_64 ;; *) target=aarch64-apple-ios-sim; clang=arm64 ;; esac
app="$RUNNER_TEMP/Typing.app"
link() { # APP FOLDER
  mkdir -p "$1"
  # shellcheck disable=SC2046
  xcrun --sdk iphonesimulator clang -target "$clang-apple-ios17.0-simulator" -fobjc-arc -Wno-deprecated-declarations \
    "$here/app/src/native.m" "$here/Views.m" "$2/$target.a" -o "$1/typing" $(cat "$2/$target.flags") -framework UIKit -framework Foundation -framework QuartzCore || return 1
  cp "$here/app/Info.plist" "$1/"
  # The real app has no manifest of scenes as long as it is built with an SDK before iOS 27's, which asks for one.
  # An app called "…26" says that it was built with Xcode 26, which iOS asks an app on an iPhone Duo.
  local sdk scenes="${SCENES:-1}"; sdk=$(xcrun --sdk iphonesimulator --show-sdk-version)
  case "$1" in *26.app)
    sdk=26.5 scenes=0
    xcrun vtool -set-build-version iossim 17.0 "$sdk" -replace -output "$1/typing.old" "$1/typing" && mv "$1/typing.old" "$1/typing" || return 1
    xcrun vtool -show-build "$1/typing"
    ;;
  esac
  case "$1" in *scenes.app) scenes=1 ;; esac
  case "${DEVICE:-}" in *Duo*)
    plutil -insert DTSDKName -string "iphonesimulator$sdk" "$1/Info.plist"; plutil -insert DTPlatformVersion -string "$sdk" "$1/Info.plist" ;;
  esac
  [ "$scenes" = 1 ] || plutil -remove UIApplicationSceneManifest "$1/Info.plist"
  codesign --force --sign - "$1"
}
# Without a library only Apple's own fields are tried.
[ ! -s "lib/$target.a" ] || link "$app" lib || exit 1
# Further libraries have other states of the app. The parts that end in "-NAME" run with the one in lib/NAME.
for library in lib/*/"$target.a"; do
  [ -s "$library" ] || continue
  folder="${library%/*}"; link "$RUNNER_TEMP/${folder##*/}.app" "$folder" || exit 1
done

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
curl --fail --location --silent --show-error --retry 6 --retry-all-errors https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -qo "$archive" -d "$RUNNER_TEMP"
cd "$here" && "$RUNNER_TEMP/xcodegen/bin/xcodegen" generate --quiet || exit 1
xcodebuild build-for-testing -quiet -project Typing.xcodeproj -scheme Typing -destination "generic/platform=iOS Simulator" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -40
ls "$RUNNER_TEMP"/dd/Build/Products/*.xctestrun || exit 1

wait; xcrun simctl bootstatus "$device" -b | tail -1
# A simulator has a keyboard plugged in unless it is told otherwise. An iPad shows only a bar for that one.
case "$type" in
  *iPad* | *Duo*)
    { xcrun simctl ui 2>&1 | head -40; ls "$(xcode-select -p)/Applications" "$(xcode-select -p)/../Applications"; } > "$out/simulators.txt" 2>&1
    # The job's own setting names iOS, and the linker would believe that.
    env -u IPHONEOS_DEPLOYMENT_TARGET xcrun --sdk macosx clang -target "$(uname -m)-apple-macos14" -fobjc-arc -framework Foundation "$here/unplug.m" -o "$RUNNER_TEMP/unplug" && "$RUNNER_TEMP/unplug" "$device" "$(xcode-select -p)" 2>&1 | tee "$out/unplug.txt"
    ;;
esac
# XCUITest can't fold or turn an iPhone Duo's simulator, nor tap it while it is open. pose.m and touch.m do it, as a test asks
# for it.
# It can also ask for what the Mac sees of the inner display, as XCUITest's own picture could leave something out.
shoots() {
  local file
  while sleep 0.1; do
    [ -s "$out/pose/shoot" ] || continue
    file=$(cat "$out/pose/shoot"); rm -f "$out/pose/shoot"
    xcrun simctl io "$device" screenshot --display=primary-1 "$file" > /dev/null 2>&1; echo "picture $?" > "$out/pose/shot"
  done
}
posing() {
  kill -0 "${shooter:-none}" 2> /dev/null || { shoots & shooter=$!; }
  kill -0 "${poser:-none}" 2> /dev/null || { xcrun simctl spawn "$device" "$RUNNER_TEMP/pose" "$out/pose" >> "$out/pose.txt" 2>&1 & poser=$!; }
  kill -0 "${toucher:-none}" 2> /dev/null || { "$RUNNER_TEMP/touch" "$device" "$(xcode-select -p)" "$out/pose" >> "$out/touch.txt" 2>&1 & toucher=$!; }
}
asks() { # LINE
  rm -f "$out/pose/done"; printf '%s\n' "$1" > "$out/pose/ask"
  for _ in $(seq 100); do [ ! -s "$out/pose/done" ] || break; sleep 0.1; done
  cat "$out/pose/done" 2> /dev/null || echo "no answer to $1"; echo
}
unfolds() { # whether it does, and what its screens are in each pose
  mkdir -p "$out/pose"; chmod 777 "$out/pose"
  xcrun --sdk iphonesimulator clang -target "$(uname -m)-apple-ios17.0-simulator" -fobjc-arc -framework Foundation "$here/pose.m" -o "$RUNNER_TEMP/pose" || return 1
  env -u IPHONEOS_DEPLOYMENT_TARGET xcrun --sdk macosx clang -target "$(uname -m)-apple-macos14" -fobjc-arc -framework Foundation -framework CoreGraphics "$here/touch.m" -o "$RUNNER_TEMP/touch" || return 1
  codesign --force --sign - "$RUNNER_TEMP/pose"; posing; sleep 5
  cat "$out/touch.txt"; grep -q "touch: ready" "$out/touch.txt" || return 1
  local line name
  for line in "angle 0" "angle 180" "turn landscape-left" "turn portrait"; do
    asks "$line"; sleep 4; name="${line// /-}"
    xcrun simctl io "$device" enumerate > "$out/pose/$name.txt" 2>&1
    xcrun simctl io "$device" screenshot "$out/pose/$name-outer.png" > /dev/null 2>&1; xcrun simctl io "$device" screenshot --display=primary-1 "$out/pose/$name-inner.png" > /dev/null 2>&1
  done
  cat "$out/pose.txt"; ls -la "$out/pose"
  # The picture of a screen that is off is black, and small.
  [ "$(stat -f %z "$out/pose/angle-180-inner.png" 2> /dev/null || echo 0)" -ge 300000 ] || grep -q "angle 180, iOS tells 180" "$out/pose.txt" || return 1
  asks "angle 0"; sleep 2
}
# The pictures of a folding iPhone are black for up to some minutes after its start.
case "$type" in *Duo*)
  for _ in $(seq 24); do
    xcrun simctl io "$device" screenshot "$RUNNER_TEMP/first.png" > /dev/null 2>&1
    [ "$(stat -f %z "$RUNNER_TEMP/first.png" 2> /dev/null || echo 0)" -lt 300000 ] || break
    sleep 10
  done
  cp "$RUNNER_TEMP/first.png" "$out/first.png"; date -u
  unfolds || { echo "the phone doesn't unfold"; exit 1; } ;;
esac
xcrun simctl spawn "$device" defaults read -g AppleKeyboards > "$out/keyboards.txt" 2>&1
[ ! -d "$app" ] || xcrun simctl install "$device" "$app" || exit 1
installed=$app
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
# On a busy Intel Mac the test at times never begins, which used up a whole job. The simulator starts anew then.
begins() { # FOLDER
  sleep 1200; [ ! -s "$1/log.txt" ] || return 0
  touch "$1/stuck"; echo "no test began within 20 minutes"
  xcrun simctl shutdown "$device"; pkill -f 'xcodebuild test-without-building'
}
# A Mac's graphics chip can fail, and no simulator there gets over that. Another Mac has to do what is left.
touch "$RUNNER_TEMP/begun"
graphics_failed() { find ~/Library/Logs/DiagnosticReports -name 'SimMetalHost*.ips' -newer "$RUNNER_TEMP/begun" 2>/dev/null | grep -q .; }
run() { # FOLDER WHO TEST...
  mkdir -p "$out/$1"; chmod 777 "$out/$1"; local name="$1" to="$out/$1" who="$2" only=() try begun; shift 2
  for t in "$@"; do only+=("-only-testing:TypingTests/$t"); done
  watch_pauses "$to" & local watcher=$!
  case "$type" in *Duo*) posing ;; esac
  # The tests only write down what they see. One that fails has lost the app or the simulator, as on a busy Mac.
  for try in 1 2; do
    begun=$SECONDS; rm -rf "$RUNNER_TEMP/$name.xcresult"; begins "$to" & local guard=$!
    TEST_RUNNER_OUT="$to" TEST_RUNNER_WHO="$who" xcodebuild test-without-building -quiet -project Typing.xcodeproj -scheme Typing -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" -resultBundlePath "$RUNNER_TEMP/$name.xcresult" "${only[@]}" > "$to/xcodebuild.txt" 2>&1 && [ -s "$to/log.txt" ] && { kill "$guard" 2>/dev/null; break; }
    kill "$guard" 2>/dev/null
    xcrun xcresulttool get test-results summary --path "$RUNNER_TEMP/$name.xcresult" --compact > "$to/failed.json" 2>&1; head -c 1500 "$to/failed.json"; echo
    if graphics_failed; then touch "$out/graphics-failed"; echo "the graphics of this Mac have failed"; break; fi
    if [ "$try" = 2 ] || { [ ! -e "$to/stuck" ] && [ $((SECONDS - begun)) -ge 600 ]; }; then break; fi
    [ ! -e "$to/stuck" ] || { sleep 5; xcrun simctl boot "$device"; xcrun simctl bootstatus "$device" -b | tail -1; }
    mkdir "$to/first"; find "$to" -maxdepth 1 -type f -exec mv {} "$to/first/" \;
  done
  kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null
  tail -5 "$to/xcodebuild.txt"; echo "=== $to, $((SECONDS / 60)) minutes"
}
# Runs a part with Apple's own field alone.
only_theirs() { local was="${TEST_RUNNER_ONLY:-}"; export TEST_RUNNER_ONLY=native; run "$@"; export TEST_RUNNER_ONLY="$was"; }
# Saves what iOS itself wrote down about the last minute, when a test asks for it with the name of a file.
tells() {
  local file
  while sleep 0.2; do
    [ -s "$out/pose/log" ] || continue
    file=$(cat "$out/pose/log"); rm -f "$out/pose/log"
    xcrun simctl spawn "$device" log show --last 50s --info --style compact --predicate 'process IN {"SpringBoard", "backboardd", "runningboardd", "typing", "Theirs"}' 2>&1 | gzip -c > "$file.gz"
    echo "$(gunzip -c "$file.gz" | wc -l) lines, $(stat -f %z "$file.gz") bytes" > "$out/pose/logged"
  done
}
# Takes the scene manifest out of Apple's own page, as the real app has none.
theirs_without_scenes() {
  local theirs; theirs=$(find "$RUNNER_TEMP/dd/Build/Products" -maxdepth 2 -name Theirs.app | head -1)
  ! plutil -extract UIApplicationSceneManifest xml1 -o /dev/null "$theirs/Info.plist" || plutil -remove UIApplicationSceneManifest "$theirs/Info.plist" || return 1
  codesign --force --sign - "$theirs" && xcrun simctl install "$device" "$theirs"
}
# Makes Apple's own page an app that was built with Xcode 26, as "link" does with ours.
theirs_of_26() { # PART
  local theirs; theirs=$(find "$RUNNER_TEMP/dd/Build/Products" -maxdepth 2 -name Theirs.app | head -1)
  xcrun vtool -set-build-version iossim 17.4 26.5 -replace -output "$theirs/old" "$theirs/Theirs" && mv "$theirs/old" "$theirs/Theirs" || return 1
  plutil -replace DTSDKName -string iphonesimulator26.5 "$theirs/Info.plist"; plutil -replace DTPlatformVersion -string 26.5 "$theirs/Info.plist"
  [ "${1##*-}" != theirs26 ] || plutil -remove UIApplicationSceneManifest "$theirs/Info.plist"
  xcrun vtool -show-build "$theirs/Theirs"
  codesign --force --sign - "$theirs" && xcrun simctl install "$device" "$theirs"
}
for part in ${PARTS:-ours typing}; do
  [ ! -e "$out/graphics-failed" ] || break
  wanted=$app; [ ! -d "$RUNNER_TEMP/${part##*-}.app" ] || wanted="$RUNNER_TEMP/${part##*-}.app"
  # Apple's own fields need none of them.
  [ "$wanted" = "$installed" ] || [ ! -d "$wanted" ] || { xcrun simctl install "$device" "$wanted" || exit 1; installed=$wanted; }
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
      with=run; [ "$part" = inside-words ] || with=only_theirs
      "$with" "$part" - TypingTests/testI1Taps TypingTests/testI2Hold TypingTests/testI3Drag TypingTests/testI4Into TypingTests/testI5Romaji TypingTests/testI6Typed TypingTests/testI7Left TypingTests/testI8LeftPinyin
      ;;
    # A word left halfway, by a tap into another field.
    left) run "$part" - TypingTests/testI7Left TypingTests/testI8LeftPinyin ;;
    # Fingers farther away from what is composed. "far-apples" does them in Apple's own field alone.
    far-words | far-apples)
      with=run; [ "$part" = far-words ] || with=only_theirs
      "$with" "$part" - TypingTests/testJ1Behind TypingTests/testJ2Above TypingTests/testJ3More
      ;;
    # What has the keyboard finish a word that is still being composed.
    finish) run "$part" - TypingTests/testK1Finish ;;
    # Our app finishes the word itself, or hides its field.
    own-words) run "$part" - TypingTests/testK2Own ;;
    # The cursor leaves our field and no other one gets it.
    leaves) run "$part" - TypingTests/testL1Leaves ;;
    # The app started anew again and again, to see whether its window shows at all. "black1-theirs0" is Apple's own page
    # without a scene manifest, and an app folder whose name ends in "scenes" has one whatever SCENES says. "black1-pages" has the
    # app's own fields as they are on main, without a menu.
    black*)
      mkdir -p "$out/pose"; chmod 777 "$out/pose"; kill -0 "${teller:-none}" 2> /dev/null || { tells & teller=$!; }
      who=ours; export TEST_RUNNER_MINUTES=16
      case "$part" in
        *-theirs0) who=theirs; theirs_without_scenes || { echo "$part wasn't made"; continue; } ;;
        *-pages) export TEST_RUNNER_MINUTES=10 TEST_RUNNER_QUITS="keyboard home" TEST_RUNNER_BLACKPAGE=form ;;
      esac
      run "$part" "$who" MenuTests/testBlack; unset TEST_RUNNER_MINUTES TEST_RUNNER_QUITS TEST_RUNNER_BLACKPAGE
      command grep -aE "^(START|CURE)" "$out/$part/log.txt" | cut -c 1-90 | tail -400
      ;;
    # The first keyboard of the app, many times. "starts-busy" does it on a Mac that has other work as well.
    starts) run "$part" ours MenuTests/testM1Starts ;;
    starts-busy)
      busy=(); for _ in 1 2 3; do yes > /dev/null & busy+=($!); done
      run "$part" ours MenuTests/testM1Starts; kill "${busy[@]}"
      ;;
    # Those of "far-words" that are more than a tap.
    far-few) run "$part" - TypingTests/testJ3More ;;
    # A field with more lines than it has room for, Apple's alone.
    scroll-apples) only_theirs "$part" - TypingTests/testJ4Scroll ;;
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
    long-theirs) run "$part" theirs MenuTests/testLongMenu ;;
    long-*) run "$part" ours MenuTests/testLongMenu ;;
    # Quick taps while the app is busy, as on a slow phone.
    busy-*) run "$part" "${part#busy-}" MenuTests/testBusy ;;
    # How long after the first tap, and how far from it, the second one makes a double tap.
    gaps-*) run "$part" "${part#gaps-}" MenuTests/testGaps ;;
    # A finger that is held in a field without the cursor.
    first-theirs) run "$part" theirs MenuTests/testFirst ;;
    first-*) run "$part" ours MenuTests/testFirst ;;
    # An iPad's keyboard is put away by its own key.
    away-theirs) run "$part" theirs MenuTests/testAway ;;
    away-*) run "$part" ours MenuTests/testAway ;;
    # Another app for a while, and iOS's list of passwords.
    switch-theirs) run "$part" theirs MenuTests/testSwitch ;;
    switch-*) run "$part" ours MenuTests/testSwitch ;;
    passwords-theirs) run "$part" theirs MenuTests/testPasswords ;;
    passwords-*) run "$part" ours MenuTests/testPasswords ;;
    # A menu that a button of the app's own opens while a text has the keyboard.
    own-*) run "$part" ours MenuTests/testOwnMenu ;;
    # What of iOS's lies over the app while a text has the keyboard.
    over-*) run "$part" ours MenuTests/testOwnWindows ;;
    edges-theirs) run "$part" theirs MenuTests/testEdges ;;
    edges-*) run "$part" ours MenuTests/testEdges ;;
    emoji-theirs) run "$part" theirs MenuTests/testEmoji ;;
    emoji-*) run "$part" ours MenuTests/testEmoji ;;
    # A page that scrolls and ends above the keyboard, as the app's forms do.
    form-theirs) run "$part" theirs MenuTests/testForm MenuTests/testFormTurned MenuTests/testFormBeside ;;
    form-*) run "$part" ours MenuTests/testForm MenuTests/testFormTurned MenuTests/testFormBeside ;;
    # Only the turns, for an iPad.
    turned-*) who=ours; [ "$part" != turned-theirs ] || who=theirs; run "$part" "$who" MenuTests/testFormTurned MenuTests/testFormBeside ;;
    # The iPhone that folds. Apple's own page as Xcode 26 builds it has scenes in "scenes26" and none in "theirs26",
    # as the real app.
    duo-* | folds-*)
      who=ours; only=(MenuTests/testDuoPoses MenuTests/testDuoFolds)
      [ "${part%%-*}" = duo ] || only=(MenuTests/testDuoFolds MenuTests/testDuoGoesOn)
      case "$part" in
        *-theirs) who=theirs ;;
        *-scenes26 | *-theirs26) who=theirs; theirs_of_26 "$part" || { echo "$part wasn't made"; continue; } ;;
      esac
      run "$part" "$who" "${only[@]}"
      ;;
    # A film of a page's end beside the keyboard.
    roll-*)
      who=ours; [ "$part" != roll-theirs ] || who=theirs
      movie="$RUNNER_TEMP/$part.mp4"
      set -m; xcrun simctl io "$device" recordVideo --codec h264 --force "$movie" & camera=$!; set +m
      sleep 2
      run "$part" "$who" MenuTests/testFormFilm
      kill -INT "$camera"; wait "$camera"
      ls -la "$movie"; [ -x "$RUNNER_TEMP/roll" ] || env -u IPHONEOS_DEPLOYMENT_TARGET xcrun --sdk macosx swiftc -suppress-warnings "$here/roll.swift" -o "$RUNNER_TEMP/roll"
      "$RUNNER_TEMP/roll" "$movie" "$out/$part"
      ;;
    # Another page over the whole app while the keyboard is there.
    cover-theirs) run "$part" theirs MenuTests/testCover ;;
    cover-*) run "$part" ours MenuTests/testCover ;;
    # A keyboard that is sent away while it still comes.
    cancel-theirs) run "$part" theirs MenuTests/testCancel ;;
    cancel-*) run "$part" ours MenuTests/testCancel ;;
    menus-theirs) run "$part" theirs MenuTests/testFormMenus ;;
    menus-*) run "$part" ours MenuTests/testFormMenus ;;
    pad-theirs) run "$part" theirs MenuTests/testFormPad ;;
    plain-theirs) export TEST_RUNNER_PLAIN=1; run "$part" theirs MenuTests/testFormPad; unset TEST_RUNNER_PLAIN ;;
    layouts-*) export TEST_RUNNER_LAYOUTS=1; run "$part" ours MenuTests/testFormPad; unset TEST_RUNNER_LAYOUTS ;;
    pad-*) run "$part" ours MenuTests/testFormPad ;;
    # An iPad's app in a window. Its keyboard has to be where it is at first, so this comes before "floats-…".
    window-*)
      who=ours; [ "$part" != window-theirs ] || who=theirs
      run "$part" "$who" MenuTests/testFormWindow
      xcrun simctl spawn "$device" defaults read com.apple.springboard > "$out/springboard.txt" 2>&1
      ;;
    # A small window that is moved. It stays small, so this comes last.
    moved-*) who=ours; [ "$part" != moved-theirs ] || who=theirs; run "$part" "$who" MenuTests/testMoved ;;
    # The same turned with its keyboard there.
    winturn-*) who=ours; [ "$part" != winturn-theirs ] || who=theirs; run "$part" "$who" MenuTests/testWindowTurned ;;
    floats-*) who=ours; [ "$part" != floats-theirs ] || who=theirs; run "$part" "$who" MenuTests/testFormFloats ;;
    # Settings, with its keyboard, beside the app. It is left in a small window, so this comes last.
    beside-*) who=ours; [ "$part" != beside-theirs ] || who=theirs; run "$part" "$who" MenuTests/testBeside ;;
    # An iPad with a keyboard of its own.
    bar-*)
      "$RUNNER_TEMP/unplug" "$device" "$(xcode-select -p)" back 2>&1 | tee "$out/plug.txt"
      who=ours; [ "$part" != bar-theirs ] || who=theirs
      run "$part" "$who" MenuTests/testFormBar
      "$RUNNER_TEMP/unplug" "$device" "$(xcode-select -p)"
      ;;
    # The same where someone has asked iOS for less motion, so that its keyboard fades in and out.
    fade-*)
      for key in ReduceMotionEnabled ReduceMotionReduceSlideTransitionsPreference; do xcrun simctl spawn "$device" defaults write com.apple.Accessibility "$key" -int 1; done
      who=ours; [ "$part" != fade-theirs ] || who=theirs
      run "$part" "$who" MenuTests/testForm
      for key in ReduceMotionEnabled ReduceMotionReduceSlideTransitionsPreference; do xcrun simctl spawn "$device" defaults delete com.apple.Accessibility "$key"; done
      ;;
    # Two quick taps before anything has the keyboard.
    quick-theirs) run "$part" theirs MenuTests/testQuick ;;
    quick-*) run "$part" ours MenuTests/testQuick ;;
    # Two taps where a text goes on in the next row.
    ends-*) run "$part" "${part#ends-}" MenuTests/testEnds ;;
    keyboards | keyboards-few)
      # In the order of the list, which starts over each time.
      export TEST_RUNNER_ADD="Korean>2-Set|Standard;Chinese, Simplified|Chinese (Simplified)|Simplified Chinese>Pinyin – QWERTY|Pinyin - QWERTY|Pinyin|QWERTY;Japanese>Romaji|QWERTY>Kana|10 Key;Chinese, Traditional|Chinese (Traditional)|Traditional Chinese>Zhuyin – Standard|Zhuyin - Standard|Zhuyin|Standard;Thai;Hebrew;Arabic;Vietnamese>Telex|Simple Telex|Standard|QWERTY"
      [ "$part" = keyboards ] || TEST_RUNNER_ADD="Chinese, Simplified|Chinese (Simplified)|Simplified Chinese>Pinyin – QWERTY|Pinyin - QWERTY|Pinyin|QWERTY;Japanese>Romaji|QWERTY>Kana|10 Key;Chinese, Traditional|Chinese (Traditional)|Traditional Chinese>Zhuyin – Standard|Zhuyin - Standard|Zhuyin|Standard"
      run keyboards - KeyboardTests/testAdd
      xcrun simctl spawn "$device" defaults read -g AppleKeyboards > "$out/keyboards.txt" 2>&1; cat "$out/keyboards.txt"
      ;;
    # What becomes of a word that is only half composed when a finger lands elsewhere.
    cuts-few) run cuts - TypingTests/testG1PinyinStart TypingTests/testG2PinyinInside TypingTests/testG3PinyinBeside TypingTests/testG4PinyinReturn TypingTests/testG5ZhuyinStart TypingTests/testG6ZhuyinField TypingTests/testG7KanaStart TypingTests/testG8KanaField TypingTests/testG9RomajiStart TypingTests/testGARomajiField TypingTests/testGCRomajiInside TypingTests/testGBKoreanStart TypingTests/testH1Drawn ;;
    cuts) run cuts - TypingTests/testG1PinyinStart TypingTests/testG2PinyinInside TypingTests/testG3PinyinBeside TypingTests/testG4PinyinReturn TypingTests/testG5ZhuyinStart TypingTests/testG6ZhuyinField TypingTests/testG7KanaStart TypingTests/testG8KanaField TypingTests/testG9RomajiStart TypingTests/testGARomajiField TypingTests/testGCRomajiInside TypingTests/testGBKoreanStart TypingTests/testH1Drawn TypingTests/testC2Switch TypingTests/testE1Korean TypingTests/testC1Pinyin TypingTests/testE5Vietnamese ;;
    languages) run typing - TypingTests/testE1Korean TypingTests/testC1Pinyin TypingTests/testC2Switch TypingTests/testC3Zhuyin TypingTests/testD1Kana TypingTests/testD2Romaji TypingTests/testE2Thai TypingTests/testE3Arabic TypingTests/testE4Hebrew TypingTests/testE5Vietnamese ;;
    typing) run typing - TypingTests ;;
    *) run typing - "TypingTests/$part" ;;
  esac
done
xcrun simctl shutdown "$device"
find ~/Library/Logs/DiagnosticReports -name '*.ips' -exec cp {} "$out/" \; 2>/dev/null
for log in "$out"/*/log.txt; do echo "=== $log"; cat "$log"; done
[ ! -e "$out/graphics-failed" ] || exit 1
