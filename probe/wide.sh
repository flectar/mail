#!/usr/bin/env bash
# wide.sh, with the arguments of forms.sh: what a finger does on a tablet, where the mail list stands beside the open message.
# shellcheck disable=SC1090,SC2016,SC2034,SC2154,SC2317
source <(sed '/^if \[\[ "\$look" == own \]\]; then$/,$d' "$(dirname "$0")/forms.sh")

note "a tablet's screen, 1280 by 800 dp"
adb shell wm size 2560x1600; adb shell wm density 320; sleep 6
density=320; screen=2560x1600; wide=1280
stop; launch > /dev/null; finished; sleep 8; quiet; insets

# The folders, the list and the message beside each other, in dp as left, top, right and bottom.
folders="100 60 355 760"; list="370 130 740 760"; message="780 140 1250 740"
# Whether a part of two pictures is the same.
same() { # same <picture> <picture> <part>
  python3 - "$out/$1.png" "$out/$2.png" "$density" "$3" <<'PY' | tee -a "$out/probe.log"
import sys
from PIL import Image, ImageChops
one, other = (Image.open(name).convert("L") for name in sys.argv[1:3])
box = tuple(int(part) * int(sys.argv[3]) // 160 for part in sys.argv[4].split())
changed = ImageChops.difference(one.crop(box), other.crop(box)).point(lambda value: 255 if value > 40 else 0)
share = changed.histogram()[255] / (changed.width * changed.height)
print(f"     {share:.4f} of {sys.argv[4]} differs")
sys.exit(share > 0.004)
PY
  return "${PIPESTATUS[0]}"
}
other() { ! same "$@"; }
# Puts the place of a text in a part of a picture into x and y.
shows() { # shows <picture> <text> <part>
  local found_x found_y left above
  read -r left above _ _ <<< "$3"
  python3 - "$out/$1.png" "$out/part.png" "$density" "$3" <<'PY'
import sys
from PIL import Image
box = tuple(int(part) * int(sys.argv[3]) // 160 for part in sys.argv[4].split())
Image.open(sys.argv[1]).crop(box).save(sys.argv[2])
PY
  read -r found_x found_y < <(place_of part "$2") || return 1
  x="$((found_x + $(px "$left")))"; y="$((found_y + $(px "$above")))"
}
at_text() { shows "$@" || { note "FAIL: $1 has no '$2' in $3"; failed=1; return 1; }; }
tap_here() { fingers down "$x" "$y" rest 60 up; sleep "${1:-2}"; }
# Takes a picture while the finger still rests where it came to.
during() { # during <picture> <seconds until then> <touches>
  adb shell "CLASSPATH=/data/local/tmp/touch.jar app_process / Touch ${*:3}" >> "$out/probe.log" 2>&1 &
  sleep "$2"; shot "$1"; wait; sleep 1.5
}
picked() { place_of "$1" "*selected" > /dev/null; }

note "a tap opens"
shot 10-list; at_text 10-list "*Ruiz" "$list" && tap_here; shot 11-opened
check "a tap opens the message beside the list" other 10-list 11-opened "$message"

note "a slow swipe over the list"
if at_text 11-opened "Design Digest" "$list"; then
  fingers down "$x" "$y" rest 300 to "$x" "$((y - $(px 200)))" 900 rest 150 up; sleep 2; shot 12-swiped
  check "the list scrolls" other 11-opened 12-swiped "$list"
  check "and the same message stays open" same 11-opened 12-swiped "$message"
  fingers down "$x" "$((y - $(px 150)))" rest 300 to "$x" "$((y + $(px 200)))" 900 rest 150 up; sleep 2; shot 13-back
  check "also on the way back" same 11-opened 13-back "$message"
fi

note "a held message"
if at_text 13-back "Design Digest" "$list"; then
  above="370 130 740 $((y * 160 / density - 30))"
  during 20-holding 3.2 down "$x" "$y" rest 5000 up; shot 21-held
  check "no toolbar comes while the finger rests" missing 20-holding "*selected"
  check "and the rows above it stay where they are" same 13-back 20-holding "$above"
  check "it is selected as the finger lifts" picked 21-held
  check "and the same message stays open" same 13-back 21-held "$message"
fi
if at_text 21-held "Rust Weekly" "$list"; then
  tap_here 1; shot 22-two
  check "a tap selects a second one" has 22-two "2 selected"
  check "and opens nothing" same 13-back 22-two "$message"
  tap_here 1; shot 23-one; at_text 23-one "Design Digest" "$list" && tap_here; shot 24-none
  check "taps take both back" missing 24-none "*selected"
fi
at_text 24-none "Design Digest" "$list" && tap_here 3; shot 25-opened
check "then a tap opens again" other 24-none 25-opened "$message"

note "a slow swipe over the open message"
fingers down "$(px 1000)" "$(px 600)" rest 300 to "$(px 1000)" "$(px 330)" 900 rest 150 up; sleep 2; shot 30-swiped
check "nothing is selected by it" no_handle 30-swiped
fingers down "$(px 1000)" "$(px 330)" rest 300 to "$(px 1000)" "$(px 600)" 900 rest 150 up; sleep 2; shot 31-back
check "nor on the way back" no_handle 31-back

note "a held word in the open message"
at_text 31-back "*Ruiz" "$list" && tap_here 3; shot 32-text
if at_text 32-text workshop "$message"; then
  fingers down "$x" "$y" rest 900 up; shot 33-word
  check "it is selected, with a handle at each end" two_handles 33-word
  fingers down "$(px 1000)" "$(px 720)" rest 60 up; shot 34-away
  check "a tap beside it ends that" no_handle 34-away
fi

note "a held message that moves"
if at_text 32-text Archive "$folders"; then
  to_x="$x"; to_y="$y"
  if at_text 32-text "Design Digest" "$list"; then
    during 40-dragged 3.6 down "$x" "$y" rest 700 to "$((x - $(px 60)))" "$y" 300 to "$to_x" "$to_y" 900 rest 3500 up; sleep 2; shot 41-dropped
    check "nothing is selected on the way" missing 40-dragged "*selected"
    check "it lands in the folder" eval '! shows 41-dropped "*Invoice customer" "$list"'
  fi
fi

note "a further message is held while one is selected"
if [[ -n "${to_x:-}" ]] && shot 50-list && at_text 50-list "Cloud Status" "$list"; then
  fingers down "$x" "$y" rest 900 up; sleep 1.5; shot 51-one
  check "the first one is selected as the finger lifts" has 51-one "1 selected"
  if at_text 51-one "*Partner meeting" "$list"; then
    during 52-holding 3.2 down "$x" "$y" rest 5000 up; shot 53-two
    check "the further one is selected while the finger rests" has 52-holding "2 selected"
    check "and stays selected after it" has 53-two "2 selected"
    tap_here 1.5; shot 54-one
    check "a tap takes it back" has 54-one "1 selected"
    during 55-both 3.6 down "$x" "$y" rest 900 to "$((x - $(px 60)))" "$y" 300 to "$to_x" "$to_y" 900 rest 3500 up; shot 56-dropped
    check "a drag that goes on from a hold takes both" has 56-dropped "*2 conversations"
    check "the first one is gone from the list" eval '! shows 56-dropped "*Notes contract" "$list"'
    check "the held one too" eval '! shows 56-dropped "*Partner meeting" "$list"'
  fi
fi

check "no crash of the app" test -z "$(adb logcat -b crash -d | grep -F "$pkg")"
adb logcat -d > "$out/logcat.txt"
adb shell wm size reset; adb shell wm density reset
note "done, failed=$failed"
exit "$failed"
