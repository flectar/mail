#!/usr/bin/env bash
# forms.sh <apk> <tests apk> <out folder> <mailbox.db.gz> <threebutton|twobutton|gestural> <own|material> <normal|small>
#
# On a running emulator: writes a message and an event, and goes through the pages with a
# field or a list, upright and with the phone held sideways. It finds its way by the texts
# on the screen, takes pictures and checks that what is typed shows above the keyboard.
# In the Material look it only goes through the lists to choose from.
set -uo pipefail
out="$3"; mailbox="$4"; navigation="$5"; look="$6"
here="$(dirname "$0")"
source "$here/android-lib.sh"
# The helpers of the longer probe, up to where its own steps start.
source <(sed -n '/^px() {/,/^adb shell settings put global hide_error_dialogs/p' "$here/turn.sh" | sed '$d')
# Before Android 11 the system's list has no bars in it. They are as high as ever.
# Every window lists where the bars are, and one that lags behind says where they were. So this
# takes what most of them say for the screen as it is held.
insets_listed() {
  adb shell dumpsys window | tr -d '\r' > "$out/window.txt"
  read -r top bottom < <(python3 -I - "$out/window.txt" "$(adb shell wm size | tr -d '\r' | sed -n 's/.*: //p' | tail -1)" 2>> "$out/probe.log" <<'PY'
import collections, re, sys
text = open(sys.argv[1], errors="replace").read()
wide, high = map(int, sys.argv[2].split("x"))
def most(names, edge):
    found = collections.Counter()
    for a in re.finditer(r"(?:%s)[^\[\n]*frame=\[(\d+),(\d+)\]\[(\d+),(\d+)\]" % names, text):
        left, top, right, bottom = map(int, a.groups())
        if left == 0 and right == wide and (top == 0 if edge == "top" else bottom == high):
            found[bottom if edge == "top" else top] += 1
    print("bars:", names, dict(found), file=sys.stderr)
    return found.most_common(1)[0][0] if found else 0
print(most("statusBars|ITYPE_STATUS_BAR", "top"), most("navigationBars|ITYPE_NAVIGATION_BAR", "bottom"))
PY
  )
  note "the app's part of the screen goes from ${top:=0} to ${bottom:=0}"
}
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
hebrew = " ".join(["\u05e9\u05dc\u05d5\u05dd", "\u05d7\u05d1\u05e8\u05d9\u05dd", "\u05d9\u05e7\u05e8\u05d9\u05dd"])
con.execute("INSERT INTO snippets (name, subject, body_text) VALUES ('Hebrew', 'Hello', ?)", ("Good morning\n" + hebrew + "\nand good night",))
con.commit(); con.close()
PY
adb push "$out/seed.db" /data/local/tmp/seed.db >> "$out/install.log" 2>&1
adb push "$here/touch.jar" /data/local/tmp/touch.jar >> "$out/install.log" 2>&1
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
has() { place_of "$1" "$2" > /dev/null; }
# The round handles in a picture just taken. The cursor's stays for four seconds after a tap.
handles() { python3 "$here/find_handle.py" "$out/$1.png" "$density" 2>> "$out/find.log"; }
handle() { handles "$1" > /dev/null; }
no_handle() { ! handle "$1"; }
two_handles() { (($(handles "$1" | wc -l) == 2)); }
# Whether the marked text of a picture begins at the tip of one handle and ends at that of another.
at_ends() { python3 "$here/find_ends.py" "$out/$1.png" "$density" | sed 's/^/     /' | tee -a "$out/probe.log"; return "${PIPESTATUS[0]}"; }
tip_of() { python3 "$here/find_ends.py" "$out/$1.png" "$density" | sed -n "s/^$2 at \([0-9]*\) \([0-9]*\),.*/\1 \2/p" | head -n 1; }
# Drags the handle at the start or at the end of a selection until its tip is under a word. The place of that word
# comes from a picture without the menu, which covers what is above the selection.
aim_x=0; aim_y=0
drag_handle() { # drag_handle <picture> start|end <picture with the word> <word> [nth] [dp from the middle of its line to the end] [dp further left]
  local x y to_x to_y side
  if ! read -r x y < <(tip_of "$1" "$2") || ! read -r to_x to_y < <(place_of "$3" "$4" "${5:-1}"); then
    note "FAIL: $1 has no handle at the $2, or $3 no '$4'"; failed=1
    return 1
  fi
  aim_x="$((to_x - $(px "${7:-0}")))"; aim_y="$((to_y + $(px "${6:-9}")))"
  side="$(px 11)"; [[ "$2" == end ]] || side="-$side"
  adb shell input swipe "$((x + side))" "$((y + $(px 11)))" "$((aim_x + side))" "$((aim_y + $(px 11)))" 900
  sleep 1.2
}
# Whether a handle hangs where the finger has taken it, at the nearest letter.
arrived() { # arrived <picture> start|end
  local x y
  read -r x y < <(tip_of "$1" "$2") || return 1
  note "     the handle at the $2 is at $x $y, and the finger took it to $aim_x $aim_y"
  ((x - aim_x < $(px 9) && aim_x - x < $(px 9) && y - aim_y < $(px 9) && aim_y - y < $(px 9)))
}
# Whether two pictures show something else in their middle.
differ() {
  python3 -c '
import sys
from PIL import Image, ImageChops
one, other = (Image.open(name).convert("L") for name in sys.argv[1:])
box = (0, one.height // 4, one.width, one.height * 3 // 4)
changed = ImageChops.difference(one.crop(box), other.crop(box)).point(lambda value: 255 if value > 40 else 0)
share = changed.histogram()[255] / (changed.width * changed.height)
print(f"     {share:.3f} of the middle differs")
sys.exit(share < 0.02)' "$out/$1.png" "$out/$2.png" | tee -a "$out/probe.log"
  return "${PIPESTATUS[0]}"
}
# Presses the handle where a picture shows it, and moves it along by so many dp.
press_handle() { # press_handle <picture> [dp to the right]
  local x y
  read -r x y < <(handles "$1") || { note "FAIL: $1 has no handle to press"; failed=1; return 1; }
  if [[ -n "${2:-}" ]]; then
    adb shell input swipe "$x" "$y" "$((x + $(px "$2")))" "$y" 700
  else
    adb shell input tap "$x" "$y"
  fi
  sleep 0.8
}
# Whether the handle is further left in the second picture, by some 60 dp.
further_left() {
  local a b
  read -r a _ < <(handles "$1"); read -r b _ < <(handles "$2")
  [[ -n "$a" && -n "$b" ]] && ((a - b > $(px 35) && a - b < $(px 85)))
}
# Some windows still list the keyboard after it has gone, so its service has a say as well.
closed() { (($(keyboard_height) < $(px 100))) || adb shell dumpsys input_method | grep -q 'mInputShown=false'; }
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
# Several touches from one process, as "down X Y to X Y MS up rest MS", in pixels. Each run of "input" takes up to
# a second to get going, so two of them can't say how soon one touch follows another.
fingers() {
  adb shell "CLASSPATH=/data/local/tmp/touch.jar app_process / Touch $*" 2>&1 | tr -d '\r' | sed 's/^/     /' | tee -a "$out/probe.log"
  sleep 1.2
}
lines() { adb shell "for i in $1; do input text \$i; input keyevent 66; done"; sleep 1.5; }
# A message that was being written as the app was stopped is in Drafts at its next start. The app says so until someone
# closes that, over the button in the corner. It is as wide as the screen, but no wider than 340 dp.
no_notice() {
  local y half
  shot at-home; y="$(row_of at-home "*saved to Drafts")"
  [[ -n "$y" ]] || return 0
  half="$((wide - 32 < 340 ? (wide - 32) / 2 : 170))"
  adb shell input tap "$(px $((wide / 2 + half - 20)))" "$((y - $(px 8)))"; sleep 1.5
  shot at-home; missing at-home "*saved to Drafts" || note "the notice about the draft is still there"
}
# The app opens with the message it showed last. Its list has the bar with Contacts below it, and a picture of a message
# can seem to have that word further up.
home() {
  local y
  no_notice
  for _ in 1 2 3; do
    shot at-home; y="$(row_of at-home Contacts -1)"
    [[ -n "$y" ]] && ((y > bottom - $(px 90))) && return 0
    back 2.5
    [[ -n "$(pid)" ]] && adb shell dumpsys window | grep -q "mCurrentFocus.*$pkg" || { launch > /dev/null; finished; sleep 3; }
  done
  note "FAIL: the list doesn't show"; failed=1
}
part() { note "$1"; turned 0; again; home; }
# Taps the text that is nearest to another one, which may be further down.
press_by() { # press_by <picture> <other text> <text> [seconds]
  local x y best="" near="" anchor high
  for _ in $(seq 14); do
    shot "$1"; anchor="$(row_of "$1" "$2")"; read -r _ high < <(size_of "$1")
    # At the very end of the screen a tap goes to the system.
    if [[ -n "$anchor" ]] && ((anchor < high - $(px 110))); then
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
    hold_at "$x" "$y"
    return 0
  fi
  note "FAIL: $1 has no '$2' to hold"; failed=1
  return 1
}
hold_at() { adb shell input swipe "$1" "$2" "$1" "$2" 900; sleep 1.5; }
# Pulls the text of a message down with the keyboard closed. The swipe starts on the text, below the bar with the formats.
pull_text() { adb shell input swipe "$(px $((wide / 2)))" "$(px 310)" "$(px $((wide / 2)))" "$(px 600)" 110; sleep 1.5; }
# Whether the row of one text has another ground than the row of the other, near its end where nothing else is.
lit() {
  local a b; a="$(row_of "$1" "$2")"; b="$(row_of "$1" "$3")"
  [[ -n "$a" && -n "$b" ]] || return 1
  python3 -c '
import sys
from PIL import Image
picture = Image.open(sys.argv[1]).convert("RGB")
one, other = (picture.getpixel((int(sys.argv[2]), int(row))) for row in sys.argv[3:])
print("     the grounds:", one, other)
sys.exit(max(abs(a - b) for a, b in zip(one, other)) < 5)' "$out/$1.png" "$(px $((wide - 60)))" "$a" "$b" | tee -a "$out/probe.log"
  return "${PIPESTATUS[0]}"
}
# Settings opens on its first section. The button before its title lists them all.
settings() {
  tap 60 -32 3; tap 30 32 2; press "$1-sidebar" Settings -1 3 || return 1
  shot "$1-general"; tap 30 32 2; press "$1-sections" Accounts 1 3
}

part "the description of an event"
tap "$((wide * 3 / 8))" -32 3; tap "$((wide - 42))" -115 3; sleep 2
typed Picnic; shot 30-title
# A thumb that rests beside a field selects nothing in it while someone types.
if read -r x y < <(place_of 30-title LOCATION || place_of 30-title TITLE); then
  adb shell "input swipe $x $y $x $y 6000 & sleep 1.5; input text Novel; sleep 1; input text Word; wait"; sleep 1
fi
shot 30-rested; check "typing goes on beside a thumb that rests" has 30-rested PicnicNovelWord
closed || back 2
press 30-event "Add a description" 1 3 8 && shot 30-description
check "an empty description has no handle" no_handle 30-description
lines "Alpha Bravo Cloud Delta Eagle Frost Grape Hotel Igloo Joker Knife"; typed Lemon; shot 31-lines
check "the line being typed shows" stands 31-lines Lemon
turned 1; shot 32-side; note "the keyboard: $(keyboard_frame)"
check "and with the phone on its side" stands 32-side Lemon
typed Tree; shot 32-side-typed; check "and what is typed there" stands 32-side-typed "*montree"
back 3; shot 33-side-keyboard-away
turned 0; shot 33-upright
press 33-tapped Eagle 1 0.4 0; shot 33-handle; check "a tap brings the handle here as well" handle 33-handle
hold 34-start Igloo; shot 34-held; check "and a held word has two" two_handles 34-held
check "which hang from where it starts and ends" at_ends 34-held
typed Violin; shot 35-replaced
check "what is typed there replaces the word that was held" stands 35-replaced Violin
check "that word is gone" missing 35-replaced Igloo
check "the one before it is not" has 35-replaced Hotel
check "nor the one after it" has 35-replaced Joker
hold 36-text Joker; shot 36-held; check "the next word has them too" at_ends 36-held
# At the start of a line the handle stands beside the marked text of the next one, not on it.
drag_handle 36-held start 36-text Hotel 1 9 17; shot 36-dragged
# There the handle touches the mark of the line below, which has its color, so the picture is for the eye.

part "a message from right to left"
tap 60 -32 3; tap "$((wide - 42))" -115 3; sleep 2; shot 37-new
# The templates are in the last menu of the format bar, which a finger pans. That button stands beside "Plain text".
if read -r x y < <(place_of 37-new "Plain text"); then
  for _ in 1 2 3 4 5; do adb shell input swipe "$((x - $(px 110)))" "$y" "$(px 20)" "$y" 200; sleep 0.8; done
  adb shell input tap "$((x - $(px 60)))" "$y"; sleep 1.5
fi
press 37-menu "*template" 1 2.5 0; press 37-templates Hebrew 1 2.5 1; shot 37-text
# The next line starts at the right, in letters that the reader of the pictures doesn't know.
row="$(row_of 37-text "Good morning")"
hold_at "$(px $((wide - 32)))" "$((row + $(px 20)))"; shot 37-held
check "a held word has two handles there too" two_handles 37-held
check "which hang outside it" at_ends 37-held
# The one at its end is at the left there, and goes on to the next word.
read -r x y < <(tip_of 37-held start)
adb shell input swipe "$((x - $(px 11)))" "$((y + $(px 11)))" "$((x - $(px 56)))" "$((y + $(px 11)))" 900; sleep 1.2; shot 37-dragged
read -r to _ < <(tip_of 37-dragged start)
check "the one at its end goes further to the left" test "$((x - to))" -gt "$(px 30)"
check "and hangs outside again" at_ends 37-dragged
typed Yonder; shot 37-replaced; check "what is typed replaces both words" has 37-replaced "*Yonder"


# An open message has its size above it.
opened() { has "$1" "100%"; }
in_list() { ! opened "$1"; }
# The first time the app is still busy with its start. The list is then where it glides to by the clock before a
# frame shows it, and the tap has to stop it all the same.
for turn in 1 2 3; do
part "a tap that stops the gliding list, $turn"
tap 60 -32 3; sleep 8
middle="$(px $((wide / 2)))"
shot "38-start-$turn"
fingers down "$middle" "$(px 560)" to "$middle" "$(px 160)" 100 up rest 400 down "$middle" "$(px 345)" rest 60 up; sleep 1; shot "38-stopped-$turn"
check "the list was on its way" differ "38-start-$turn" "38-stopped-$turn"
check "the tap that stops it opens no message" in_list "38-stopped-$turn"
adb shell input tap "$middle" "$(px 345)"; sleep 2.5; shot "38-opened-$turn"
check "and the next one does" opened "38-opened-$turn"
done


adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar' '$out/logcat.txt'"
# The tests of the view that keyboards write to, on this Android. They end the app.
adb shell am instrument -w -e class dev.slint.android.InputConnectionTest "$pkg.test/androidx.test.runner.AndroidJUnitRunner" | tr -d '\r' > "$out/instrumented.log"
check "the input view passes its own tests" grep -q '^OK (' "$out/instrumented.log"
rm -f "$out/scrolling.png" "$out/returning.png" "$out/at-home.png"
note "done, failed=$failed"
exit "$failed"
