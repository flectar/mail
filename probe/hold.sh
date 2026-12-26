#!/usr/bin/env bash
# hold.sh, with the arguments of forms.sh: what a held finger, a swipe across a message and a pull do, what the phone
# plays for them, and what shows above a finger on a handle.
# shellcheck disable=SC1090
source <(sed '/^if \[\[ "\$look" == own \]\]; then$/,$d' "$(dirname "$0")/forms.sh")

middle="$(px $((wide / 2)))"; row="$(px 330)"
# What the phone was asked to play for the app, one line each. A newer Android names the feedback.
vibrations() {
  adb shell dumpsys "$( ((api >= 31)) && echo vibrator_manager || echo vibrator)" 2>&1 | tr -d '\r' | tee "$out/vibrator.txt" |
    grep "$pkg" | grep -v 'mCurrentVibration\|allowlist' | sed 's/^ *//' || true
}
felt() { # felt <step>: what is new since the step before
  vibrations > "$out/felt-now.txt"
  diff <(sort "$out/felt-before.txt") <(sort "$out/felt-now.txt") | sed -n 's/^> /     played: /p' | cut -c1-260 | tee -a "$out/probe.log" > "$out/felt-$1.txt"
  cp "$out/felt-now.txt" "$out/felt-before.txt"
  note "$1: the phone was asked to play $(wc -l < "$out/felt-$1.txt")"
}
# Drags a finger and takes the picture while it rests at the end of its way.
resting() { # resting <picture> <x> <y> <ms before it goes> <to x> <to y>
  adb shell "CLASSPATH=/data/local/tmp/touch.jar app_process / Touch down $2 $3 rest $4 to $5 $6 600 rest 6000 up" >> "$out/probe.log" 2>&1 &
  sleep "$((($4 + 600) / 1000 + 2)).4"; shot "$1"; wait; sleep 1
}
# For the app to read the system's settings again.
away_and_back() { adb shell input keyevent KEYCODE_HOME; sleep 2; launch > /dev/null; sleep 3; }
delay() { adb shell settings put secure long_press_timeout "$1"; note "Android's hold time is $1 ms"; }
at_list() { shot "$1"; place_of "$1" Contacts > /dev/null; }
# The recognizer reads "1 selected" as "@ selected" at times.
picked() { place_of "$1" "*selected" > /dev/null; }

adb shell settings put system haptic_feedback_enabled 1
adb shell settings put system vibrate_on 1
part "a held message"
vibrations > "$out/felt-before.txt"
note "a motor: $(adb shell cmd vibrator_manager list 2>&1 | tr -d '\r' | head -3 | tr '\n' ' ')"
delay 400; away_and_back
fingers down "$middle" "$row" rest 520 up; shot 10-held; felt 10-held
check "a message that was held for 0.52 s is selected" picked 10-held
back 2; shot 11-back; check "Back ends that" missing 11-back "*selected"
fingers down "$middle" "$row" rest 300 up; sleep 2; shot 12-tapped; felt 12-tapped
check "0.3 s open it" missing 12-tapped "*selected"
check "and the list is gone" missing 12-tapped Contacts
part "a longer time, as chosen in Android's settings"
delay 1000; away_and_back; home
fingers down "$middle" "$row" rest 800 up; sleep 2; shot 13-longer
check "0.8 s don't select it then" missing 13-longer "*selected"
part "and held for longer than that"
fingers down "$middle" "$row" rest 1200 up; shot 14-held; felt 14-held
check "1.2 s do" picked 14-held
delay 400

part "a swipe across a message"
felt 20-before
fingers down "$(px 300)" "$row" to "$(px 285)" "$row" 60 to "$(px 180)" "$row" 300 rest 150 to "$(px 292)" "$row" 300 rest 150 up
shot 20-swiped; felt 20-swiped
check "the row went back" at_list 20-swiped
part "a pull down from the top"
felt 30-before
fingers down "$middle" "$(px 200)" to "$middle" "$(px 480)" 500 rest 150 to "$middle" "$(px 225)" 400 rest 150 up
shot 30-pulled; felt 30-pulled

part "a held word and its handles"
tap "$((wide - 42))" -115 3; sleep 2
typed Lunch; back 2
into_message 40-empty
typed "alpha%sbravo%scharlie%sdelta"; shot 40-typed
felt 40-before
hold 40-typed bravo; shot 41-held; felt 41-held
check "a handle at each end" two_handles 41-held
read -r x y < <(tip_of 41-held end) || { x="$middle"; y="$(px 400)"; note "FAIL: no handle at the end"; failed=1; }
x="$((x + $(px 11)))"; y="$((y + $(px 11)))"
resting 42-dragged "$x" "$y" 200 "$((x + $(px 60)))" "$y"; shot 43-let-go; felt 43-let-go
note "42-dragged should show letters above the finger, 43-let-go none"
# From where the handle stands now.
if read -r x y < <(tip_of 43-let-go end); then x="$((x + $(px 11)))"; y="$((y + $(px 11)))"; else note "FAIL: no handle after the drag"; failed=1; fi
resting 44-past-the-end "$x" "$y" 200 "$((x + $(px 200)))" "$y"; shot 45-let-go
note "44-past-the-end should show the last letters"
# The app has a magnifier of its own for a finger that selects without a handle.
adb shell input tap "$middle" "$((top + $(px 258)))"; sleep 1.5; shot 46-again
if read -r _ y < <(place_of 46-again "alpha bravo charlie delta" || place_of 46-again "*delta"); then
  resting 47-beside "$(px $((wide - 40)))" "$y" 900 "$(px $((wide - 90)))" "$y"
  note "47-beside should show the last letters too, and no empty place"
else note "FAIL: no text to select beside"; failed=1; fi

part "a word held in a field that has no cursor yet"
marked() { HANDLES="$look" python3 "$here/is_marked.py" "$out/$1.png" "$density" "$2" "$3" >> "$out/probe.log"; }
tap "$((wide - 42))" -115 3; sleep 2
adb shell input tap "$middle" "$((top + $(px 186)))"; sleep 1.5
typed "Picnic%stomorrow"
into_message 59-message
shot 60-typed
if read -r x y < <(place_of 60-typed Picnic); then
  check "the word isn't marked yet" eval '! marked 60-typed "$x" "$y"'
  felt 60-before
  adb shell "CLASSPATH=/data/local/tmp/touch.jar app_process / Touch down $x $y rest 7000 up" >> "$out/probe.log" 2>&1 &
  sleep 3.4; shot 61-resting; felt 61-resting; wait; sleep 1.2; shot 62-lifted; felt 62-lifted
  check "it is while the finger rests" marked 61-resting "$x" "$y"
  if ((api >= 31)); then
    check "which can be felt then" test -s "$out/felt-61-resting.txt"
    check "and not again as the finger lifts" test ! -s "$out/felt-62-lifted.txt"
  fi
  check "a handle at each end once it lifts" two_handles 62-lifted
  typed Party; shot 63-typed
  check "typing replaces it" has 63-typed "Party tomorrow"
else note "FAIL: no subject to hold"; failed=1; fi

part "three quick taps, which a busy phone gets to late"
# Each time the same words are typed over what is selected. If that wasn't all of the line, the row has more of them.
thrice() { # thrice <name> <three words>
  local x y lost=0 words="${2// /%s}"
  typed "$words"; shot "70-$1"
  # The keyboard may suggest the last word, further down.
  if ! read -r x y < <(place_of "70-$1" "$(cut -d' ' -f2 <<< "$2")"); then note "FAIL: no words to tap in the $1"; failed=1; return; fi
  note "the words of the $1 are at $x $y"
  for n in $(seq 12); do
    fingers down "$x" "$y" rest 40 up rest 160 down "$x" "$y" rest 40 up rest 160 down "$x" "$y" rest 40 up > /dev/null
    typed "$words"; shot "71-$1-$n"
    if same_row "70-$1" "71-$1-$n" "$y"; then rm -f "$out/71-$1-$n.png"; else lost=$((lost + 1)); fi
  done
  shot "72-$1"
  note "three taps in the $1 were lost $lost of 12 times"
  check "three quick taps take all of the line in the $1" test "$lost" = 0
  check "and it is still there" has "72-$1" "$2"
}
tap "$((wide - 42))" -115 3; sleep 2
adb shell input tap "$middle" "$((top + $(px 186)))"; sleep 1.5
thrice subject "one two three"
into_message 69-message
thrice message "red blue green"

part "a held address in the details of an open message"
fingers down "$middle" "$row" rest 80 up; sleep 3; shot 50-open
# Its line with the people it went to opens the details.
if read -r x y < <(place_of 50-open "*rustweekly*"); then
  adb shell input tap "$x" "$y"; sleep 2; shot 55-details
  # Spaces don't count, so the header's "to Test User" would be "testuser" too.
  if read -r x y < <(place_of 55-details "*localhost*"); then
    felt 55-before
    fingers down "$x" "$y" rest 520 up; sleep 1; shot 56-held; felt 56-held
    check "it opens a menu" has 56-held "Copy email address"
    if ((api >= 31)); then check "which can be felt" test -s "$out/felt-56-held.txt"; fi
    back 1; shot 57-back; check "Back closes the menu alone" has 57-back "*localhost*"
  else note "FAIL: no address in the details"; failed=1; fi
  back 1
else note "FAIL: no line that opens the details"; failed=1; fi

part "a word of an open message"
if read -r x y < <(place_of 50-open "*metrics"); then
  resting 51-dragged "$x" "$y" 900 "$((x + $(px 50)))" "$y"
  adb shell input tap "$middle" "$(px 700)"; sleep 1.5
  resting 52-past-the-end "$x" "$y" 900 "$(px $((wide - 24)))" "$y"
  note "51-dragged and 52-past-the-end should show letters above the finger"
else note "FAIL: no text to hold in the message"; failed=1; fi

check "no crash of the app" test -z "$(adb logcat -b crash -d | grep -F "$pkg")"
adb logcat -d > "$out/logcat.txt"
note "done, failed=$failed"
exit "$failed"
