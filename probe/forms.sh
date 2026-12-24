#!/usr/bin/env bash
# forms.sh <apk> <tests apk> <out folder> <mailbox.db.gz> <threebutton|twobutton|gestural> own <normal|small>
#
# On a running emulator: writes a message and an event, and goes through the pages with a
# field or a list, upright and with the phone held sideways. It finds its way by the texts
# on the screen, takes pictures and checks that what is typed shows above the keyboard.
set -uo pipefail
out="$3"; mailbox="$4"; navigation="$5"; look="$6"
here="$(dirname "$0")"
source "$here/android-lib.sh"
# The helpers of the longer probe, up to where its own steps start.
source <(sed -n '/^px() {/,/^adb shell settings put global hide_error_dialogs/p' "$here/turn.sh" | sed '$d')
# Before Android 11 the system's list has no bars in it. They are as high as ever.
eval "$(declare -f insets | sed '1s/insets/insets_listed/')"
insets() {
  insets_listed
  if ((bottom == 0)); then
    top="$(px 24)"
    bottom="$(($(adb shell wm size | tr -d '\r' | sed -n 's/.*x\([0-9]*\)$/\1/p' | tail -1) - $(px 48)))"
    note "taken as $top to $bottom"
  fi
}
# Nor does it have the keyboard. Its window says what it covers of the screen.
eval "$(declare -f keyboard_frame | sed '1s/keyboard_frame/keyboard_listed/')"
keyboard_frame() {
  ((api < 30)) || { keyboard_listed; return; }
  adb shell dumpsys input_method | grep -q 'mInputShown=true' || return 0
  adb shell dumpsys window InputMethod | tr -d '\r' | tee "$out/keyboard-window.txt" | python3 -c '
import re, sys
text = sys.stdin.read()
frame = re.search(r"\bmFrame=\[(-?\d+),(-?\d+)\]\[(\d+),(\d+)\]", text)
inset = re.search(r"mGivenVisibleInsets=\[(-?\d+),(-?\d+)\]", text)
if frame:
    left, top, right, bottom = map(int, frame.groups())
    print(left, top + (int(inset.group(2)) if inset else 0), right, bottom)'
}
# A small phone has the same picture on fewer of its own pixels, 360 by 780.
if [[ "${7:-}" == small ]]; then
  adb shell wm size 1080x2340
  adb shell wm density 480
  sleep 4
fi
api="$(adb shell getprop ro.build.version.sdk | tr -d '\r')"
# Android 9 puts black around a screen with fewer pixels, and a tap doesn't count those.
screen="$(adb shell wm size | tr -d '\r' | sed -n 's/.*: //p' | tail -1)"
shot() {
  adb exec-out screencap -p > "$out/$1.png"
  python3 "$here/crop_to.py" "$out/$1.png" "$screen"
}
density="$(adb shell wm density | tr -d '\r' | sed -n 's/.*: //p' | tail -1)"
note "API $api, $(adb shell wm size | tr -d '\r'), density $density, $navigation, $look"
adb shell settings put global hide_error_dialogs 1
adb shell settings put system accelerometer_rotation 0
adb shell settings put system user_rotation 0

change() { # change <threebutton|twobutton|gestural>
  if ((api >= 29)); then
    adb shell cmd overlay enable-exclusive --category "com.android.internal.systemui.navbar.$1" >> "$out/overlay.log" 2>&1
  elif [[ "$1" == twobutton ]]; then
    adb shell settings put secure swipe_up_to_switch_apps_enabled 1
  else
    adb shell settings put secure swipe_up_to_switch_apps_enabled 0
  fi
  sleep 5
}
turned() { adb shell settings put system accelerometer_rotation 0; adb shell settings put system user_rotation "$1"; sleep 3.5; }
# The picture lies on its side.
lies() { python3 -c 'import sys; from PIL import Image; w, h = Image.open(sys.argv[1]).size; sys.exit(w < h)' "$out/$1.png"; }
light() { adb shell cmd uimode night "$1" >> "$out/probe.log" 2>&1; sleep 2.5; }
again() { stop; launch > /dev/null; finished; sleep 4; quiet; insets; }
# A page upright and sideways, light and dark.
four() {
  shot "$1-up-light"
  turned 1; shot "$1-side-light"; check "the phone lies on its side for $1" lies "$1-side-light"
  light yes; shot "$1-side-dark"
  turned 0; shot "$1-up-dark"
  light no
}

change "$navigation"
install_fresh "$1"
adb install -r "$2" >> "$out/install.log" 2>&1
((api < 33)) || adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS
for keyboard in $(adb shell pm list packages -d | tr -d '\r' | sed -n 's/^package://p' | grep -i inputmethod); do
  adb shell pm enable "$keyboard" >> "$out/install.log" 2>&1
done
adb shell settings put secure show_ime_with_hard_keyboard 1
launch
finished
sleep 6
stop
adb shell run-as "$pkg" mkdir -p files/data
python3 - "$mailbox" "$out/seed.db" <<'PY'
import gzip, json, shutil, sqlite3, sys
with gzip.open(sys.argv[1]) as source, open(sys.argv[2], "wb") as target:
    shutil.copyfileobj(source, target)
con = sqlite3.connect(sys.argv[2])
con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps({"undoSendSeconds": 10, "theme": "system"}),))
con.commit(); con.close()
PY
adb push "$out/seed.db" /data/local/tmp/seed.db >> "$out/install.log" 2>&1
adb shell "run-as $pkg sh -c 'rm -f files/data/flectar-mail.db-wal files/data/flectar-mail.db-shm; cp /data/local/tmp/seed.db files/data/flectar-mail.db'"
rm "$out/seed.db"
light no


wide="$(($(adb shell wm size | tr -d '\r' | sed -n 's/.*: \([0-9]*\)x.*/\1/p' | tail -1) * 160 / density))"
note "$wide dp wide"
size_of() { python3 -c 'import sys; from PIL import Image; print(*Image.open(sys.argv[1]).size)' "$out/$1.png"; }
place_of() { python3 "$here/find_text.py" "$out/$1.png" "$2" "${3:-1}" 2>> "$out/find.log"; }
# Moves what is in the middle of the screen up by so many dp, or down below 0.
scroll() {
  local w h by top=0 over
  shot scrolling; read -r w h < <(size_of scrolling); by="$(px "$1")"
  read -r _ over _ <<< "$(keyboard_frame)" || true
  if [[ -n "${over:-}" ]]; then
    # The rows above a message's text and the bar with Send don't scroll with it.
    top="$((w < h ? $(px 330) : $(px 30)))"; h="$((over - (w < h ? $(px 70) : $(px 50))))"
    local most="$((h - top - $(px 8)))"
    ((by > most)) && by="$most"; ((by < -most)) && by="$((-most))"
  fi
  adb shell input swipe "$((w / 2))" "$(((top + h + by) / 2))" "$((w / 2))" "$(((top + h - by) / 2))" "${2:-500}"
  sleep 1.5
}
# Taps a text, and looks further down for it where the screen doesn't show it.
press() { # press <picture> <text> [nth] [seconds] [scrolls]
  local x y
  for _ in $(seq 0 "${5:-4}"); do
    shot "$1"
    if read -r x y < <(place_of "$1" "$2" "${3:-1}"); then
      adb shell input tap "$x" "$y"; sleep "${4:-2}"
      return 0
    fi
    scroll 160
  done
  note "FAIL: $1 has no '$2' to tap"; failed=1
  return 1
}
# Whether a picture just taken shows a text above the keyboard.
stands() {
  local y over
  read -r _ y < <(place_of "$1" "$2" "${3:-1}") || return 1
  [[ -n "$y" ]] || return 1
  read -r _ over _ <<< "$(keyboard_frame)" || true
  ((y < ${over:-100000}))
}
row_of() { place_of "$1" "$2" "${3:-1}" | cut -d' ' -f2; }
# Whether two texts are on one line, and whether the second is further down than the first.
beside() { local a b; a="$(row_of "$1" "$2")"; b="$(row_of "$1" "$3")"; [[ -n "$a" && -n "$b" ]] && ((a - b < $(px 10) && b - a < $(px 10))); }
under() { local a b; a="$(row_of "$1" "$2")"; b="$(row_of "$1" "$3")"; [[ -n "$a" && -n "$b" ]] && ((b - a > $(px 12))); }
missing() { ! place_of "$1" "$2" > /dev/null; }
closed() { (($(keyboard_height) < $(px 100))); }
open() { ! closed; }
# The keyboard's own key for Return, the round green one.
return_key() {
  local x y
  shot returning
  if read -r x y < <(python3 "$here/return_key.py" "$out/returning.png"); then
    adb shell input tap "$x" "$y"
  else
    note "the keyboard's Return isn't found, so a key event stands in"
    adb shell input keyevent KEYCODE_ENTER
  fi
  sleep 1.5
}
typed() { adb shell input text "$1"; sleep 1.5; }
lines() { adb shell "for i in $1; do input text Line\$i; input keyevent 66; done"; sleep 1.5; }
# The app opens with the message it showed last. Its list has the bar with Contacts below it.
home() {
  for _ in 1 2 3; do
    shot at-home
    place_of at-home Contacts > /dev/null && return 0
    back 2.5
    [[ -n "$(pid)" ]] && adb shell dumpsys window | grep -q "mCurrentFocus.*$pkg" || { launch > /dev/null; finished; sleep 3; }
  done
  note "FAIL: the list doesn't show"; failed=1
}
part() { note "$1"; turned 0; again; home; }
# Taps the text that is nearest to another one, which may be further down.
press_by() { # press_by <picture> <other text> <text> [seconds]
  local x y best="" near="" anchor
  for _ in 0 1 2 3 4 5 6 7 8; do
    shot "$1"; anchor="$(row_of "$1" "$2")"
    if [[ -n "$anchor" ]]; then
      for nth in 1 2 3 4; do
        read -r x y < <(place_of "$1" "$3" "$nth") || break
        local far="$((y > anchor ? y - anchor : anchor - y))"
        if [[ -z "$best" ]] || ((far < best)); then best="$far"; near="$x $y"; fi
      done
      # shellcheck disable=SC2086
      if [[ -n "$near" ]] && ((best < $(px 90))); then adb shell input tap $near; sleep "${4:-2}"; return 0; fi
      best=""; near=""
    fi
    scroll 200
  done
  note "FAIL: $1 has no '$3' by '$2'"; failed=1
  return 1
}
# Holds a text for as long as Android waits before it selects, and longer.
hold() { # hold <picture> <text> [nth]
  local x y
  shot "$1"
  if read -r x y < <(place_of "$1" "$2" "${3:-1}"); then
    adb shell input swipe "$x" "$y" "$x" "$y" 900; sleep 1.5
    return 0
  fi
  note "FAIL: $1 has no '$2' to hold"; failed=1
  return 1
}
# Settings opens on its first section. The button before its title lists them all.
settings() {
  tap 60 -32 3; tap 30 32 2; press "$1-sidebar" Settings -1 3 || return 1
  shot "$1-general"; tap 30 32 2; press "$1-sections" Accounts 1 3
}

part "a new message"
tap "$((wide - 42))" -115 3; sleep 2
typed ana@example.com; return_key; shot 10-address; return_key
typed Lunch; shot 10-subject; return_key
typed Hello; shot 10-text
check "Return makes the address, and the next one goes on to Subject" beside 10-text Subject Lunch
check "Return goes on from there to the text" under 10-text Subject Hello
turned 1; shot 11-side; note "the keyboard: $(keyboard_frame)"
check "the line being typed shows sideways" stands 11-side Hello
typed Side; shot 11-side-typed; check "and what is typed there" stands 11-side-typed HelloSide

part "a new message on a phone that lies on its side"
tap "$((wide - 42))" -115 3; sleep 2
turned 1; shot 12-to
note "the keyboard: $(keyboard_frame)"
shot 12-strip; read -r _ over _ <<< "$(keyboard_frame)" || true
# The text is right above the keyboard, or above the bar with Send where there is room for it.
if ((${over:-0} > $(px 140))); then up=58; else up=12; fi
adb shell input tap "$(($(size_of 12-strip | cut -d' ' -f1) / 2))" "$((${over:-0} - $(px "$up")))"; sleep 2
shot 12-text-tapped; typed Tapped; shot 12-text-typed
check "what is typed after a tap into the strip of text shows" stands 12-text-typed Tapped
turned 0; shot 13-upright; check "it is in the text" under 13-upright Subject Tapped
check "and not in To" missing 13-upright "To Tapped"

part "a long draft"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 20-menu "Edit as new" && sleep 3
open && back 2
shot 20-opened
for _ in 1 2 3; do scroll 420; done; shot 20-end
check "scrolling leaves the keyboard closed" closed
press 21-tapped Unsubscribe -1 2; sleep 1; shot 21-typing; note "the keyboard: $(keyboard_frame)"
check "the keyboard is open" open
check "the tapped line shows above it" stands 21-typing "You are receiving"
typed Zebra; shot 21-typed
check "the line being typed shows above it" stands 21-typed "You are receiving"
for _ in $(seq 24); do scroll -150 110; shot 22-start; stands 22-start "Roadmap contract" && break; done
check "the draft scrolls to its start beside the keyboard" stands 22-start "Roadmap contract"
back 3; shot 23-keyboard-away; check "Back closed the keyboard" closed
check "and the draft stays where it was" stands 23-keyboard-away "Roadmap contract"
# A slow finger, which rests before it moves.
adb shell input swipe "$(px $((wide / 2)))" "$(px 480)" "$(px $((wide / 2)))" "$(px 420)" 1500; sleep 1.5
shot 24-slow; check "a slow swipe opens no keyboard" closed
typed Yak; shot 25-typed-again
check "the cursor stayed at the end while the draft scrolled" stands 25-typed-again "You are receiving"
# A word held far from the cursor.
closed || back 2
for _ in $(seq 16); do scroll -420 110; shot 26-start; stands 26-start "Roadmap contract" && break; done
hold 26-start Roadmap; shot 27-held; typed Yonder; shot 28-replaced
check "what is typed replaces the word that was held" stands 28-replaced "Yonder contract"
check "and nothing else" missing 28-replaced "Roadmap contract"

part "the description of an event"
tap "$((wide * 3 / 8))" -32 3; tap "$((wide - 42))" -115 3; sleep 2
typed Picnic; back 2
press 30-event "Add a description" 1 3 && shot 30-description
lines "1 2 3 4 5 6 7 8 9 10 11"; typed Line12; shot 31-lines
check "the line being typed shows" stands 31-lines Line12
turned 1; shot 32-side; note "the keyboard: $(keyboard_frame)"
check "and with the phone on its side" stands 32-side Line12
typed Side; shot 32-side-typed; check "and what is typed there" stands 32-side-typed Line12Side
back 3; shot 33-side-keyboard-away
turned 0; shot 33-upright
hold 33-upright Line9; shot 34-held; typed Nine; shot 35-replaced
check "what is typed there replaces the word that was held" stands 35-replaced Nine
check "that word is gone" missing 35-replaced Line9
check "the one before it is not" stands 35-replaced Line8

part "the labels of a message"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 40-menu "Manage labels" && shot 40-labels
check "the labels leave the keyboard closed" closed
turned 1; shot 41-side
press 42-search "Search labels" 1 3 0; shot 42-keyboard; note "the keyboard: $(keyboard_frame)"
check "a tap into the search opens it" open
typed a; shot 42-typed
back 2; back 2; shot 43-back

part "a message to another folder"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 50-menu "Move to" && shot 50-folders
check "the folders leave the keyboard closed" closed
turned 1; shot 51-side; scroll 100; shot 51-side-scrolled
back 2; shot 52-back

part "a message for later"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 60-menu Snooze && shot 60-snooze
turned 1; shot 61-side
press 62-side Date 1 2; shot 62-date
scroll 200; shot 62-end

part "the calendar's month"
tap "$((wide * 3 / 8))" -32 3; press 70-calendar Month; shot 70-month
turned 1; shot 71-side
scroll 110; shot 72-scrolled
scroll 110; scroll 110; scroll 110; shot 73-end
scroll -60; shot 74-bars
turned 0; shot 75-upright

part "connecting an account"
settings 80 && press 80-accounts "Add mail account" 1 3 8 && shot 80-form
turned 1; shot 81-side
press 82-side "Usually your email" 1 2; shot 82-username; note "the keyboard: $(keyboard_frame)"
typed someone; shot 82-typed; check "what is typed shows" stands 82-typed someone
back 2; scroll 160; scroll 160; scroll 160; shot 83-end
check "the form's last button can be reached" stands 83-end Cancel
turned 0; shot 83-upright

part "the folders of an account"
settings 90 && press_by 91-account "Which folders show" Choose 3 && shot 91-folders
turned 1; shot 92-side
for _ in 1 2 3 4 5 6; do scroll 150; done; shot 92-end
turned 0; shot 93-upright

adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar' '$out/logcat.txt'"
rm -f "$out/scrolling.png" "$out/returning.png" "$out/at-home.png"
note "done, failed=$failed"
exit "$failed"
