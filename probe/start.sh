#!/usr/bin/env bash
# start.sh <apk> <out folder>: the very package for a phone on an emulator that translates its code, and what its
# first message asks people to try.
set -uo pipefail
apk="$1"; out="$2"; here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$out"
pkg=com.flectar.mail.touchtest
failed=0
note() { echo "== $*" | tee -a "$out/probe.log"; }
check() { local what="$1"; shift; if "$@"; then note "PASS: $what"; else note "FAIL: $what"; failed=1; fi; }
shot() { adb exec-out screencap -p > "$out/$1.png"; }
place_of() { python3 "$here/find_text.py" "$out/$1.png" "$2" "${3:-1}" 2>> "$out/find.log"; }
has() { place_of "$1" "$2" > /dev/null; }
fingers() {
  adb shell "CLASSPATH=/data/local/tmp/touch.jar app_process / Touch $*" 2>&1 | tr -d '\r' | sed 's/^/     /' | tee -a "$out/probe.log"
  sleep 1.2
}
# Waits until a new picture shows a text.
shows() { # shows <picture> <text> <times>
  local _
  for _ in $(seq "$3"); do shot "$1"; has "$1" "$2" && return 0; sleep 4; done
  return 1
}
# Puts the place of a text into x and y, and looks again while the page isn't there yet.
find_place() { # find_place <picture> <text> [nth]
  local _
  for _ in 1 2 3 4; do
    shot "$1"
    read -r x y < <(place_of "$1" "$2" "${3:-1}") && return 0
    sleep 3
  done
  note "FAIL: $1 has no '$2'"; failed=1
  return 1
}
press() { local x y; find_place "$@" || return 1; adb shell input tap "$x" "$y"; sleep 2.5; }
hold() { local x y; find_place "$@" || return 1; fingers "down $x $y rest 900 up"; }

note "API $(adb shell getprop ro.build.version.sdk | tr -d '\r'), it runs $(adb shell getprop ro.product.cpu.abilist | tr -d '\r')"
adb shell settings put global hide_error_dialogs 1
adb shell settings put secure show_ime_with_hard_keyboard 1
adb shell settings put secure stylus_handwriting_enabled 0
adb push "$here/touch.jar" /data/local/tmp/touch.jar > "$out/install.log" 2>&1
result="$(adb install -g "$apk" 2>&1)"; note "install: ${result##*$'\n'}"
[[ "$result" == *Success* ]] || exit 1
adb shell am start -W -n "$pkg/com.flectar.mail.IconOrange" 2>&1 | tr -d '\r' | tee "$out/launch.log"
check "the made-up mail is there" shows 10-list "What to try" 30
# In its first minutes a new phone chooses its colors, and Android starts what is open anew for them.
sleep 60
check "it is still there" shows 10-settled "What to try" 10

note "a held message"
hold 11-before "What to try"; shot 12-held
check "it is ticked" has 12-held "*selected"
adb shell input keyevent KEYCODE_BACK; sleep 2

note "back to the top"
fingers "down 540 1700 to 540 600 250 up rest 1500"; fingers "down 540 1700 to 540 600 250 up rest 1500"
shot 13-scrolled
check "the list is scrolled" bash -c '! python3 "$1/find_text.py" "$2/13-scrolled.png" "What to try" > /dev/null 2>&1' _ "$here" "$out"
# The bar with Mail hides on the way down and comes back with a short way up.
fingers "down 540 900 to 540 1250 400 up rest 1500"
press 13-bar Mail -1; sleep 1.5
check "and back at its top" shows 14-top "What to try" 3

note "copy the message"
press 15-list "What to try"; sleep 3
hold 16-message "removed"; sleep 1
press 17-word "Select all"; sleep 1
press 18-all "Copy"; sleep 1
adb shell input keyevent KEYCODE_BACK; sleep 2

note "write a new one"
# The button in the corner, above the tabs.
shot 20-list
read -r wide high < <(python3 -c 'import sys; from PIL import Image; print(*Image.open(sys.argv[1]).size)' "$out/20-list.png")
density="$(adb shell wm density | tr -d '\r' | sed -n 's/.*: //p' | tail -1)"
read -r _ tabs < <(place_of 20-list Mail -1) || tabs=$((high - 40 * density / 160))
adb shell input tap $((wide - 42 * density / 160)) $((tabs - 75 * density / 160)); sleep 3
hold 21-new "*your message"; shot 22-menu
check "the text alone can be pasted too" has 22-menu "*as plain text"
press 22-menu "Paste"; sleep 2; shot 23-pasted
check "the text is there" has 23-pasted "*another app"
# Its beginning, with the heading, the bold words and the bullets.
fingers "down 540 850 to 540 1450 300 up rest 1200"; fingers "down 540 850 to 540 1450 300 up rest 1200"; fingers "down 540 850 to 540 1450 300 up rest 1200"
shot 24-beginning
check "from its beginning" has 24-beginning "*made up"
adb shell dumpsys activity exit-info "$pkg" 2> /dev/null | tr -d '\r' > "$out/exits.txt"
adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c '! grep -aE "Fatal signal|FATAL EXCEPTION" "$1" | grep -a "$2"' _ "$out/logcat.txt" "$pkg"
note "done, failed=$failed"
exit "$failed"
