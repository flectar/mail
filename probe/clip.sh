#!/usr/bin/env bash
# clip.sh, with the arguments of forms.sh: how a text with its formatting and a picture get from another app into a
# message, by the menu that Android shows over a held text, and from the message to another app.
# shellcheck disable=SC1090
source <(sed '/^if \[\[ "\$look" == own \]\]; then$/,$d' "$(dirname "$0")/forms.sh")

middle="$(px $((wide / 2)))"
adb push "$here/clip.jar" /data/local/tmp/clip.jar >> "$out/install.log" 2>&1
# What another app puts there or finds there.
clip() {
  adb shell "CLASSPATH=/data/local/tmp/clip.jar app_process / Clip $*" 2>&1 | tr -d '\r' > "$out/clip.txt"
  cut -c1-700 "$out/clip.txt" | sed 's/^/     /' | tee -a "$out/probe.log"
}
coded() { printf '%s' "$1" | base64 -w0; }
finds() { grep -qE -- "$1" "$out/clip.txt"; }
finds_no() { ! finds "$1"; }
# A new message with the cursor in its text, which is held until Android's menu shows.
# The first line stands 258 dp below the phone's bar. Further down is the paperclip once a small phone's keyboard is open.
writing() { part "$1"; line="$((top + $(px 258)))"; tap "$((wide - 42))" -115 3; sleep 2; adb shell input tap "$middle" "$line"; sleep 2; }
held() { hold_at "$middle" "$line"; sleep 1; shot "$1"; }
# Its gray words are hard to read for tesseract, so it goes by its place below the title, From and To.
subject_row() { x="$middle"; y="$((top + $(px 186)))"; }
# An item of the menu. The ones that find no room there are behind its last button.
choose() { # choose <picture> <item>
  if has "$1" "$2"; then press "$1-again" "$2" 1 2 0; else
    note "$2 isn't in the first row of the menu, so its last button is pressed"
    local x y; read -r x y < <(place_of "$1" "Select all" || place_of "$1" "Paste") || { note "FAIL: no menu"; failed=1; return 1; }
    for right in 62 90 120; do
      adb shell input tap "$((x + $(px "$right")))" "$y"; sleep 1.5; shot "$1-more"
      if has "$1-more" "$2"; then press "$1-more" "$2" 1 2 0; return 0; fi
    done
    note "FAIL: no '$2' in the menu"; failed=1
  fi
}
copied() { # copied <picture> <a word to hold>
  hold "$1" "$2"; shot "$1-held"; choose "$1-held" "Select all"; sleep 1; shot "$1-all"; choose "$1-all" "Copy"; clip get
}

html='<p>Plain <b>Boldly</b> and <i>Slanted</i></p><ul><li>Apple</li><li>Pear</li></ul>'
text=$'Plain Boldly and Slanted\nApple\nPear'
clip html "$(coded "$text")" "$(coded "$html")"

writing "a text with its formatting"
held 60-menu; check "Paste is in the menu" has 60-menu Paste
choose 60-menu Paste; shot 61-pasted
check "the words are there" has 61-pasted Boldly
check "and the list" has 61-pasted Apple
copied 62 Slanted
check "another app finds the words" finds 'text: .*Boldly'
check "and what is bold" finds 'html: .*(<b[ >]|<strong|font-weight: *(bold|[67]00)).*Boldly'
check "and the list" finds 'html: .*<li'

clip html "$(coded "$text")" "$(coded "$html")"
writing "the same text without it"
held 63-menu; choose 63-menu "Paste as plain text"; shot 64-pasted
check "the words are there" has 64-pasted Boldly
copied 65 Slanted
check "nothing is bold" finds_no 'html: .*(<b[ >]|<strong|font-weight: *(bold|[67]00)).*Boldly'

clip html "$(coded "Lunch today")" "$(coded "<b>Lunch</b> today")"
writing "a field that takes no formatting"
subject_row; adb shell input tap "$x" "$y"; sleep 1.5; hold_at "$x" "$y"; sleep 1; shot 66-menu
check "its menu has Paste" has 66-menu Paste
check "but not as plain text" missing 66-menu "Paste as plain"
choose 66-menu Paste; shot 67-pasted
check "the words are there" has 67-pasted "Lunch today"

note "a picture"
python3 - "$out/sunset.png" <<'PY'
import sys
from PIL import Image, ImageDraw
picture = Image.new("RGB", (300, 160), (230, 120, 40)); draw = ImageDraw.Draw(picture)
draw.ellipse((110, 40, 190, 120), fill=(255, 220, 90)); picture.save(sys.argv[1])
PY
adb push "$out/sunset.png" /sdcard/Pictures/sunset.png >> "$out/install.log" 2>&1
if ((api >= 30)); then adb shell content call --uri content://media --method scan_volume --arg external_primary; else
  adb shell am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d file:///sdcard/Pictures/sunset.png; fi >> "$out/install.log" 2>&1
sleep 3
id="$(adb shell content query --uri content://media/external/images/media --projection _id:_data | tr -d '\r' | sed -n 's/.*_id=\([0-9]*\),.*sunset\.png.*/\1/p' | tail -1)"
note "Android knows it as ${id:-nothing}"
writing "a picture from another app"
clip picture "content://media/external/images/media/$id" image/png
held 68-menu; choose 68-menu Paste; sleep 2; shot 69-pasted
python3 - "$out/69-pasted.png" <<'PY' | tee -a "$out/probe.log"
import sys
from PIL import Image
picture = Image.open(sys.argv[1]).convert("RGB"); near = lambda a, b: all(abs(x - y) < 24 for x, y in zip(a, b))
print("     its color shows at", sum(near(p, (230, 120, 40)) for p in picture.getdata()), "places")
PY

# What a field tells the keyboard about itself.
asks() { # asks <what it is> <flags that it should have> <flags that it shouldn't have> <the action of Return>
  local type options
  # What the keyboard has now. The system's own list before that begins with another app.
  read -r type options < <(adb shell dumpsys input_method | tr -d '\r' | sed -n '/mInputEditorInfo:/,$p' | sed -nE 's/.*inputType=0x([0-9a-f]+) imeOptions=0x([0-9a-f]+).*/\1 \2/p' | head -n 1)
  note "$1: inputType 0x${type:-?}, imeOptions 0x${options:-?}"
  check "$1 is as it should be" eval "(((0x${type:-0} & ($2)) == ($2) && (0x${type:-0} & ($3)) == 0 && (0x${options:-0} & 0xff) == $4))"
}
capitals=0x4000; corrects=0x8000; nothing=0x80000; lines=0x20000
# In a message's Subject field.
subject() { adb shell input tap "$x" "$y"; sleep 1.5; }
tapped() { local all=""; for _ in $(seq "$1"); do all+=" down $2 $3 rest 60 up rest 110"; done; fingers "$all"; }

clip text "$(coded 'ok 👨‍👩‍👧')"
writing "two and three taps in a field"
asks "the text of a message" "$capitals|$corrects|$lines" "$nothing" 0
subject_row; subject; asks "Subject" "$capitals|$corrects" "$nothing|$lines" 0
typed "alpha%sbeta%sgamma"; shot 70-typed
check "the words are there" has 70-typed "alpha beta gamma"
read -r x y < <(place_of 70-typed beta) || true
tapped 2 "$x" "$y"; shot 71-word
check "two quick taps select a word" two_handles 71-word
check "from its start to its end" at_ends 71-word
typed delta; shot 72-over
check "and typing replaces it" has 72-over "alpha delta gamma"
tapped 3 "$x" "$y"; shot 73-all
check "three quick taps select the line" two_handles 73-all
choose 73-all Paste; shot 74-pasted
adb shell input keyevent KEYCODE_DEL; sleep 1; shot 75-deleted
typed "yes"; tapped 3 "$x" "$y"; shot 76-all; choose 76-all Copy; clip get
check "one Backspace took the whole emoji" finds '^text: ok yes$'
part "the list of mail's search"
shot 77-list; read -r x y < <(place_of 77-list "Search mail") && { subject; asks "a search" 0 "$capitals|$corrects|$lines" 3; }
shot 77-search

check "no crash of the app" test -z "$(adb logcat -b crash -d | grep -F "$pkg")"
adb logcat -d > "$out/logcat.txt"
note "done, failed=$failed"
exit "$failed"
