#!/usr/bin/env bash
# forms.sh <apk> <tests apk> <out folder> <mailbox.db.gz> <threebutton|twobutton|gestural> <own|material> <normal|small>
#
# On a running emulator: writes a message and an event, and goes through the pages with a
# field or a list, upright and with the phone held sideways. It finds its way by the texts
# on the screen, takes pictures and checks that what is typed shows above the keyboard.
# In the Material look it only goes through the lists to choose from.
set -uo pipefail
out="$3"; mailbox="$4"; navigation="$5"; look="$6"
# The finders of handles ask for the look's color.
export HANDLES="$look"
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
  # Android's own "input swipe" waits for the app at each movement, so on a slow phone its last one can be far from the end.
  fingers down "$((x + side))" "$((y + $(px 11)))" rest 60 to "$((aim_x + side))" "$((aim_y + $(px 11)))" 800 rest 250 up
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
# Whether two pictures show the same words in a row.
same_row() { # same_row <picture> <picture> <y>
  python3 "$here/same_row.py" "$out/$1.png" "$out/$2.png" "$3" "$density" | tee -a "$out/probe.log"
  return "${PIPESTATUS[0]}"
}
# Taps into an empty message, by the words it shows. It starts further down in some looks.
into_message() { # into_message <picture>
  local x y
  shot "$1"
  if ! read -r x y < <(place_of "$1" "*your message"); then
    x="$(px $((wide / 2)))"; y="$((top + $(px 262)))"; note "the message's own words aren't found in $1"
  fi
  adb shell input tap "$x" "$y"; sleep 2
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
# closes that, over the button in the corner and what is being typed. Its text takes two lines on a phone, and its
# button to close it is 22 dp from its end.
no_notice() {
  local y half
  shot at-home; y="$(row_of at-home "*you were writing")"
  [[ -n "$y" ]] || return 0
  half="$((wide - 32 < 388 ? (wide - 32) / 2 : 194))"
  adb shell input tap "$(px $((wide / 2 + half - 22)))" "$((y + $(px 8)))"; sleep 1.5
  shot at-home; missing at-home "*you were writing" || note "the notice about the draft is still there"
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

if [[ "$look" == own ]]; then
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
turned 0; shot 13-upright; check "it is in the text" eval 'under 13-upright Subject Tapped || under 13-upright From Tapped'
check "and not in To" missing 13-upright "To Tapped"

part "a long draft"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 20-menu "Edit as new" && sleep 3
open && back 2
shot 20-opened
for _ in 1 2 3; do scroll 420; done; shot 20-end
check "scrolling leaves the keyboard closed" closed
check "and brings no handle" no_handle 20-end
press 21-tapped Unsubscribe -1 1; shot 21-handle; sleep 4; shot 21-typing
note "the keyboard: $(keyboard_frame)"
check "the keyboard is open" open
check "the tapped line shows above it" stands 21-typing "You are receiving"
check "the tap brings the cursor's handle" handle 21-handle
check "which goes by itself after four seconds" no_handle 21-typing
press 21-tapped-again "metrics migration" -1 0.4; shot 21-handle-again
press_handle 21-handle-again; shot 21-menu
press_handle 21-menu; shot 21-menu-closed
press_handle 21-menu-closed -60; shot 21-dragged
check "a tap on the handle opens the menu" has 21-menu "Select all"
check "and the next one closes it" missing 21-menu-closed "Select all"
check "a handle takes the cursor along" further_left 21-menu-closed 21-dragged
press 21-tapped-last Unsubscribe -1 1
typed Zebra; shot 21-typed
check "the line being typed shows above it" stands 21-typed "You are receiving"
check "a letter hides the handle" no_handle 21-typed
for _ in $(seq 24); do scroll -150 110; shot 22-start; stands 22-start "Roadmap contract" && break; done
check "the draft scrolls to its start beside the keyboard" stands 22-start "Roadmap contract"
back 3; shot 23-keyboard-away; check "Back closed the keyboard" closed
check "and the draft stays where it was" stands 23-keyboard-away "Roadmap contract"
# Slow fingers. Each has gone 8 dp, from where on it scrolls, before a long press would begin.
for ms in 1200 1500 1800 2000 2200; do
  adb shell input swipe "$(px $((wide / 2)))" "$(px 480)" "$(px $((wide / 2)))" "$(px 420)" "$ms"; sleep 1
  adb shell input swipe "$(px $((wide / 2)))" "$(px 420)" "$(px $((wide / 2)))" "$(px 480)" "$ms"; sleep 1
done
shot 24-slow; check "slow swipes open no keyboard" closed
check "and bring no handle" no_handle 24-slow
typed Yak; shot 25-typed-again
check "the cursor stayed in its place while the draft scrolled" stands 25-typed-again "*ZebraYak"
# A word held far from the cursor.
closed || back 2
for _ in $(seq 20); do pull_text; shot 26-start; stands 26-start "Roadmap contract" && break; done
hold 26-start contract 2; shot 27-held; check "a held word has a handle at each end" two_handles 27-held
check "they hang from where the word starts and ends" at_ends 27-held
press 27-copy Copy 1 1 0; shot 27-copied
hold 27-copied quarterly; shot 27-held-again; typed Yonder; shot 28-replaced
check "what is typed replaces the word that was held" stands 28-replaced "*review Yonder"
check "and nothing else" has 28-replaced "*contract draft review"
check "that word is gone from there" missing 28-replaced "review quarterly"
sleep 4; row="$(row_of 28-replaced Subject)"
adb shell input tap "$(px 95)" "$((row + $(px 43)))"; sleep 0.6; shot 28-bold
check "Bold brings no handle" no_handle 28-bold
# The handles take the letters under the finger, over lines of any height.
for _ in 1 2 3 4 5; do shot 28-text; stands 28-text Status 2 && break; scroll -40; done
hold 28-text workshop; shot 28-ends; check "the handles hang there on a line of plain text too" at_ends 28-ends
drag_handle 28-ends end 28-text summary; shot 28-end-dragged
check "the one at the end goes where the finger takes it" arrived 28-end-dragged end
check "and the marked text ends there" at_ends 28-end-dragged
check "the menu is back then" has 28-end-dragged Copy
drag_handle 28-end-dragged start 28-text draft; shot 28-start-dragged
check "so does the one at the start" arrived 28-start-dragged start
check "and the marked text starts there" at_ends 28-start-dragged
drag_handle 28-start-dragged start 28-text Status 2 13; shot 28-heading
check "also up to a line with larger text" arrived 28-heading start
check "where the marked text starts then" at_ends 28-heading
press 28-cleared feedback 1 5 0; shot 28-rested; check "a tap puts the handles away" no_handle 28-rested
# A finger that stops the gliding text and rests there presses nothing. Without it the text goes further.
middle="$(px $((wide / 2)))"
at_top() { for _ in $(seq 24); do scroll -150 110; shot "$1"; stands "$1" Status 2 && break; done; scroll -150 110; scroll -150 110; shot "$1"; }
flick=(down "$middle" "$(px 400)" to "$middle" "$(px 290)" 80 up)
at_top 29-begin; fingers "${flick[@]}"; sleep 1.5; shot 29-free
at_top 29-start; fingers "${flick[@]}" rest 200 down "$middle" "$(px 345)" rest 900 up; shot 29-stopped
check "the text was on its way" differ 29-start 29-stopped
check "the finger stopped it" differ 29-stopped 29-free
check "a finger that stops the gliding text opens no menu" missing 29-stopped "Select all"
check "and brings no handle" no_handle 29-stopped
hold 29-subject Notes; shot 29-held; check "a word held in a field without the cursor is selected" two_handles 29-held
check "and the menu shows" has 29-held Copy
typed Novel; shot 29-replaced; check "typing replaces it as well" has 29-replaced "*Status Novel"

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
  for _ in 1 2 3 4; do fingers down "$((x - $(px 110)))" "$y" to "$(px 40)" "$y" 150 up rest 500; done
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
fingers down "$((x - $(px 11)))" "$((y + $(px 11)))" rest 60 to "$((x - $(px 56)))" "$((y + $(px 11)))" 800 rest 250 up; shot 37-dragged
read -r to _ < <(tip_of 37-dragged start)
check "the one at its end goes further to the left" test "$((x - to))" -gt "$(px 30)"
check "and hangs outside again" at_ends 37-dragged
typed Yonder; shot 37-replaced; check "what is typed replaces both words" has 37-replaced "*Yonder"

fi

# An open message has its size above it.
# The reader misses what the Material look puts into an outlined box, such as the zoom of 100%.
opened() { has "$1" "100%" || has "$1" "Test User"; }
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

part "the labels of a message"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 40-menu "Manage labels" && shot 40-labels
check "the labels leave the keyboard closed" closed
turned 1; shot 41-side
press 42-search "Search labels" 1 2 0; shot 42-keyboard; note "the keyboard: $(keyboard_frame)"
check "a tap into the search opens it" open
check "and an empty field has no handle" no_handle 42-keyboard
typed a; shot 42-typed
back 2; back 2; shot 43-back

part "a message to another folder"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 50-menu "Move to" && shot 50-folders
check "the folders leave the keyboard closed" closed
# A finger on a row, taken away without a tap. The command for it came with Android 11.
if ((api >= 30)) && read -r x y < <(place_of 50-folders Spam); then
  adb shell input motionevent DOWN "$x" "$y"; sleep 0.6; shot 50-pressed
  adb shell input motionevent CANCEL "$x" "$y"; sleep 1
  check "a row shows the finger on it" lit 50-pressed Spam Trash
fi
adb shell input keyevent KEYCODE_DPAD_DOWN; sleep 0.8; adb shell input keyevent KEYCODE_DPAD_DOWN; sleep 0.8; shot 50-marked
check "the arrow keys mark a row that shows" lit 50-marked Spam Trash
turned 1; shot 51-side; scroll 100; shot 51-side-scrolled
back 2; shot 52-back

part "a message for later"
tap 60 -32 3; tap 200 150 3; tap "$((wide - 32))" 30 2
press 60-menu Snooze && shot 60-snooze
turned 1; shot 61-side
press 62-side Date 1 2; shot 62-date
scroll 200; shot 62-end
# The button at the end of the date opens its picker. The time is on the same line, right behind that button.
pick_a_date() { # pick_a_date <picture>
  local row x y n; row="$(row_of "$1" Dec)"; [[ -n "$row" ]] || return 1
  for n in 1 2 3 4 5; do
    read -r x y < <(place_of "$1" "8:00" "$n") || return 1
    if ((y - row < $(px 10) && row - y < $(px 10))); then
      adb shell input tap "$((x - $(px 62)))" "$y"; sleep 1.5; return 0
    fi
  done
  return 1
}
check "the date's button is there" pick_a_date 62-end; shot 63-picker
check "the picker shows its month sideways" has 63-picker "*December"
[[ "$look" != own ]] || check "and its last button" has 63-picker Today
turned 0; shot 64-picker-upright
check "both show upright as well" has 64-picker-upright "*December"
check "with the last button" has 64-picker-upright Today
turned 1; shot 65-picker-side; check "and after another turn" has 65-picker-side "*December"
back 2; shot 66-picker-closed; check "Back closes the picker alone" has 66-picker-closed Snooze

if [[ "$look" == own ]]; then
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
check "an empty field has no handle" no_handle 82-username
# The field is below its name, and its hint too pale for the reader.
shot 82-hold; read -r x y < <(place_of 82-hold Username) && hold_at "$((x + $(px 40)))" "$((y + $(px 30)))"; shot 82-held
check "a long press in it offers to paste what was copied" has 82-held Paste
typed someone; shot 82-typed; check "what is typed shows" stands 82-typed someone
check "and typing closes that menu" missing 82-typed Paste
back 2; for _ in 1 2 3 4 5; do scroll 110; done; shot 83-end
check "the form's last button can be reached" stands 83-end Cancel
turned 0; shot 83-upright

part "the folders of an account"
settings 90 && press_by 91-account "Which folders show" Choose 3 && shot 91-folders
turned 1; shot 92-side
for _ in 1 2 3 4 5 6; do scroll 150; done; shot 92-end
turned 0; shot 93-upright
fi

adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar' '$out/logcat.txt'"
# The tests of the view that keyboards write to, on this Android. They end the app.
adb shell am instrument -w -e class dev.slint.android.InputConnectionTest "$pkg.test/androidx.test.runner.AndroidJUnitRunner" | tr -d '\r' > "$out/instrumented.log"
check "the input view passes its own tests" grep -q '^OK (' "$out/instrumented.log"
rm -f "$out/scrolling.png" "$out/returning.png" "$out/at-home.png"
note "done, failed=$failed"
exit "$failed"
