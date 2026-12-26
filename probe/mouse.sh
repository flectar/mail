#!/usr/bin/env bash
# mouse.sh, with the arguments of forms.sh: the menu that a mouse's right button opens in the text fields.
# shellcheck disable=SC1090
source <(sed '/^if \[\[ "\$look" == own \]\]; then$/,$d' "$(dirname "$0")/forms.sh")

middle="$(px $((wide / 2)))"
adb push "$here/clip.jar" /data/local/tmp/clip.jar >> "$out/install.log" 2>&1
adb push "$here/mouse.jar" /data/local/tmp/mouse.jar >> "$out/install.log" 2>&1
clip() {
  adb shell "CLASSPATH=/data/local/tmp/clip.jar app_process / Clip $*" 2>&1 | tr -d '\r' > "$out/clip.txt"
  cut -c1-400 "$out/clip.txt" | sed 's/^/     /' | tee -a "$out/probe.log"
}
coded() { printf '%s' "$1" | base64 -w0; }
finds() { grep -qE -- "$1" "$out/clip.txt"; }
mouse() {
  adb shell "CLASSPATH=/data/local/tmp/mouse.jar app_process / Mouse $*" 2>&1 | tr -d '\r' | sed 's/^/     /' | tee -a "$out/probe.log"
  sleep 1.5
}
# Clicks an entry of the open menu.
pick() { # pick <picture> <entry>
  local x y
  if read -r x y < <(place_of "$1" "$2"); then mouse left "$x" "$y"; else note "FAIL: no '$2' in $1"; failed=1; fi
}

menu_part() {
part "a message's subject"
tap "$((wide - 42))" -115 3; sleep 2
shot 79-rows
# The rows, by the word at the beginning of one. They are lower where the letters are larger.
read -r _ subject < <(place_of 79-rows Subject) || subject="$((top + $(px 170)))"
to="$((subject - $(px 41)))"
note "the subject is at $subject, the recipients at $to"
clip text "$(coded 'Lunch on Friday')"
mouse left "$middle" "$subject"; shot 80-focus
mouse right "$middle" "$subject"; shot 81-menu
check "a right click opens a menu with Paste" has 81-menu Paste
pick 81-menu Paste; shot 82-pasted
check "Paste brings the words" has 82-pasted "Lunch on Friday"
mouse right "$middle" "$subject"; shot 83-menu
pick 83-menu "Select all"; shot 84-all
mouse right "$middle" "$subject"; shot 85-menu
clip text "$(coded 'something else')"
pick 85-menu Copy; clip get
check "Copy gives them to another app" finds '^text: Lunch on Friday$'
mouse right "$middle" "$subject"; shot 86-menu
pick 86-menu Cut; shot 87-cut
check "Cut takes them away" missing 87-cut "Lunch on Friday"

note "a recipient"
clip text "$(coded 'ada@example.com')"
mouse right "$middle" "$to"; shot 88-menu
pick 88-menu Paste; shot 89-pasted
# The reader takes the @ for other letters, so the app gives the address back.
clip text "$(coded 'something else')"
mouse right "$middle" "$to"; shot 89-menu
pick 89-menu "Select all"
mouse right "$middle" "$to"; shot 89-all
pick 89-all Copy; clip get
check "a pasted address is there" finds '^text: ada@example.com$'
}
[[ "${ONLY:-}" == clicks ]] || menu_part

# Three clicks take the whole line, also where the app gets to them late. The same words are typed over that, so the row
# has more of them if a click was lost.
thrice() { # thrice <name> <three words>
  local x y lost=0 words="${2// /%s}"
  typed "$words"; shot "70-$1"
  # The keyboard may suggest the last word, further down.
  if ! read -r x y < <(place_of "70-$1" "$(cut -d' ' -f2 <<< "$2")"); then note "FAIL: no words to click in the $1"; failed=1; return; fi
  note "the words of the $1 are at $x $y"
  for n in $(seq 12); do
    mouse quick left "$x" "$y" rest 40 left "$x" "$y" rest 40 left "$x" "$y"
    typed "$words"; shot "71-$1-$n"
    if same_row "70-$1" "71-$1-$n" "$y"; then rm -f "$out/71-$1-$n.png"; else lost=$((lost + 1)); fi
  done
  shot "72-$1"
  note "three clicks in the $1 were lost $lost of 12 times"
  check "three quick clicks take all of the line in the $1" test "$lost" = 0
  check "and it is still there" has "72-$1" "$2"
}
part "three quick clicks"
tap "$((wide - 42))" -115 3; sleep 2
adb shell input tap "$middle" "$((top + $(px 186)))"; sleep 1.5
thrice subject "one two three"
into_message 69-message
thrice message "red blue green"

if [[ "${ONLY:-}" == clicks ]]; then note "done, failed=$failed"; exit "$failed"; fi
part "a finger beside the mouse"
tap "$((wide - 42))" -115 3; sleep 2
adb shell input tap "$middle" "$subject"; sleep 1.5; typed Lunch
note "a finger still gets Android's own menu"
hold_at "$middle" "$subject"; sleep 1; shot 90-held

check "no crash of the app" test -z "$(adb logcat -b crash -d | grep -F "$pkg")"
adb logcat -d > "$out/logcat.txt"
note "done, failed=$failed"
exit "$failed"
