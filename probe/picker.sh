#!/usr/bin/env bash
# picker.sh <apk> <tests apk> <out folder> <mailbox.db.gz> <threebutton|twobutton|gestural> own <normal|small>
#
# On a running emulator, with the keyboard open on a phone held sideways: the
# folder picker. It takes pictures.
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
# A small phone has the same picture on fewer of its own pixels, 360 by 780.
if [[ "${7:-}" == small ]]; then
  adb shell wm size 1080x2340
  adb shell wm density 480
  sleep 4
fi
api="$(adb shell getprop ro.build.version.sdk | tr -d '\r')"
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
note "a message to another folder, $wide wide"
again
tap 60 -32 3
tap 200 150 3
sleep 1
shot 1-message
tap "$((wide - 80))" 30 3
shot 2-picker-upright; note "upright, the keyboard: $(keyboard_frame)"
turned 1
shot 3-picker; note "sideways, the keyboard: $(keyboard_frame)"
if [[ "$(adb shell dumpsys input_method | tr -d '\r')" != *mInputShown=true* ]]; then
  note "the field is tapped for its keyboard"
  adb shell input tap "$(($(adb shell wm size | tr -d '\r' | sed -n 's/.*x\([0-9]*\)$/\1/p' | tail -1) / 2))" "$(px 60)"; sleep 3
  shot 3-picker-tapped; note "after a tap, the keyboard: $(keyboard_frame)"
fi
adb shell input text a; sleep 2
shot 4-picker-typed
light yes; shot 4-picker-typed-dark; light no
adb shell input text rch; sleep 2
shot 5-picker-arch
back 3
shot 6-picker-keyboard-away
turned 0
shot 7-picker-upright
turned 1
adb shell input keyevent KEYCODE_ENTER; sleep 3
shot 8-chosen
adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar' '$out/logcat.txt'"
note "done, failed=$failed"
exit "$failed"
