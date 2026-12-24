#!/usr/bin/env bash
# buttons.sh <apk> <tests apk> <out folder> <mailbox.db.gz> <threebutton|twobutton|gestural> <own|material>
#
# On a running emulator with a phone's screen: what the app shows behind
# Android's navigation, on every kind of page, upright and sideways, light
# and dark. It takes pictures. The package holds one look under both
# libraries' names.
set -uo pipefail
out="$3"; mailbox="$4"; navigation="$5"; look="$6"
here="$(dirname "$0")"
source "$here/android-lib.sh"
# The helpers of the longer probe, up to where its own steps start.
source <(sed -n '/^px() {/,/^adb shell settings put global hide_error_dialogs/p' "$here/turn-old.sh" | sed '$d')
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
turned() { adb shell settings put system user_rotation "$1"; sleep 3; }
light() { adb shell cmd uimode night "$1" >> "$out/probe.log" 2>&1; sleep 2.5; }
again() { stop; launch > /dev/null; finished; sleep 4; quiet; insets; }
# A page upright and sideways, light and dark.
four() {
  shot "$1-up-light"
  turned 1; shot "$1-side-light"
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

note "the list"
again
adb shell dumpsys window | tr -d '\r' | grep -iE 'navigationBars|tappableElement|ITYPE_NAVIGATION|ITYPE_BOTTOM_TAPPABLE' | head -12 | tee -a "$out/probe.log"
width="$(adb shell wm size | tr -d '\r' | sed -n 's/.*: \([0-9]*\)x.*/\1/p' | tail -1)"
shot 1-list
adb shell input swipe "$((width / 2))" "$(px 600)" "$((width / 2))" "$(px 300)" 400
sleep 2
four 1-list-scrolled

note "an open message"
again
tap 200 110 4
four 2-message
if ((api >= 29)); then
  # The other kind of navigation, with the page still open.
  other=gestural; [[ "$navigation" == gestural ]] && other=threebutton
  change "$other"; quiet; insets; shot "2-message-then-$other"
  change "$navigation"; quiet; insets; shot "2-message-then-$navigation"
fi

note "the composer with its keyboard"
again
if [[ "$look" == own ]]; then tap "${WRITE_X:-369}" "${WRITE_Y:--115}" 3; else tap 326 -108 3; fi
sleep 2
four 5-composer
back 3
shot 5-composer-no-keyboard

note "calendar and contacts"
again
tap 154 -32 3
shot 6-calendar
tap 360 -32 3
adb shell input swipe "$((width / 2))" "$(px 600)" "$((width / 2))" "$(px 300)" 400
sleep 2
shot 6-contacts

note "Settings"
again
tap 60 -32 3 # Mail, which the app doesn't start with after Contacts
tap 30 32 2
shot 3-drawer-light
light yes; shot 3-drawer-dark; light no
tap 118 -32 3
adb shell input swipe "$((width / 2))" "$(px 600)" "$((width / 2))" "$(px 480)" 500
sleep 2
four 4-settings

adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar|could not read whether' '$out/logcat.txt'"
note "done, failed=$failed"
exit "$failed"
