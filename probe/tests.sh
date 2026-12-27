#!/usr/bin/env bash
# tests.sh <apks> <out> <bench.db.gz> : the app's Android tests on the shrunk package, then what Android starts by itself, on the release.
set -uo pipefail
apks="$1"; out="$2"; here="$(dirname "$0")"; source "$here/android-lib.sh"
adb root; sleep 4; adb wait-for-device; adb shell settings put global hide_error_dialogs 1
adb install "$apks/shrunk.apk"; adb install "$apks/shrunk-test.apk"
adb shell am instrument -w -r -e notClass com.flectar.mail.GoogleProbe com.flectar.mail.test/androidx.test.runner.AndroidJUnitRunner | tr -d '\r' > "$out/tests.txt"
grep -E "^OK|^Tests run|FAILURES|INSTRUMENTATION_(FAILED|CODE)|shortMsg|longMsg" "$out/tests.txt" | tee -a "$out/probe.log"; grep -c "STATUS_CODE: 0" "$out/tests.txt"; grep -B1 -A14 "stack=" "$out/tests.txt" | head -150
adb logcat -d > "$out/tests-logcat.txt"; adb uninstall com.flectar.mail.test > /dev/null
install_fresh "$apks/release.apk"; adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS
d=/data/data/$pkg/files/data
launch > /dev/null; sleep 12; shot 01-first; stop
gzip -dc "$3" > "$out/seed.db"; adb push "$out/seed.db" /data/local/tmp/seed.db > /dev/null; rm "$out/seed.db"
adb shell "o=\$(stat -c %u:%g $d); rm -f $d/flectar-mail.db-wal $d/flectar-mail.db-shm; cp /data/local/tmp/seed.db $d/flectar-mail.db; chown \$o $d/flectar-mail.db; restorecon -R $d; ls -la $d"
step() { # step NAME COMMAND... : with the process ended before it, as the system does; then what became of it
  local name="$1"; shift; adb shell input keyevent KEYCODE_HOME; sleep 2; adb shell "kill -9 \$(pidof $pkg)" 2> /dev/null; sleep 1; adb logcat -c
  note "$name (process before: '$(pid)')"; adb shell "$@" 2>&1 | tr -d '\r' | tail -4 | tee -a "$out/probe.log"; sleep 8; echo "   process after: '$(pid)'" | tee -a "$out/probe.log"; shot "$name"
  adb logcat -d > "$out/$name-logcat.txt"; grep -E "FATAL|panicked|ClassNotFound|NoSuchMethod|NoClassDef|UnsatisfiedLink|VerifyError|Unable to|SecurityException|Start proc .*$pkg|flectar-mail" "$out/$name-logcat.txt" | cut -c1-240 | head -12 | tee -a "$out/probe.log"
}
main="-a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n $pkg/.IconOrange"
step 02-list "am start -W $main"
step 03-again-after-the-system-ended-it "am start -W $main"
step 04-share-text "am start -W -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT 'shared words' -n $pkg/.FlectarActivity"
adb push "$out/01-first.png" /sdcard/Download/shared.png > /dev/null; adb shell content call --uri content://media --method scan_volume --arg external_primary > /dev/null 2>&1; sleep 3
id="$(adb shell "content query --uri content://media/external/images/media --projection _id" | tr -d '\r' | sed -n 's/.*_id=//p' | tail -1)"
# As the shell user: Android takes no grant from root.
step 05-share-file "su 2000 am start -W -a android.intent.action.SEND -t image/png --eu android.intent.extra.STREAM content://media/external/images/media/$id --grant-read-uri-permission -n $pkg/.FlectarActivity"
step 06-mailto "am start -W -a android.intent.action.VIEW -c android.intent.category.BROWSABLE -d mailto:ann@example.com"
r=flectar-mail://notification/flectar-mail-notification%3A1%3B
read_state() { adb shell "am force-stop $pkg; rm -rf /data/local/tmp/now; mkdir /data/local/tmp/now; cp $d/flectar-mail.db* /data/local/tmp/now/"; rm -rf now; adb pull /data/local/tmp/now now > /dev/null; note "message 859 read ($1): $(python3 -c "import sqlite3; print(sqlite3.connect('now/flectar-mail.db').execute('select is_read from messages where id = 859').fetchone())")"; }
read_state before
adb shell am start -W $main > /dev/null; sleep 6 # force-stop keeps broadcasts away until the next start
step 07-button "am broadcast -n $pkg/.NotificationActionReceiver -d '${r}read%3B1%3B859%3B859' --es tag message-1-859"
adb shell dumpsys jobscheduler | tr -d '\r' | grep -E "JOB #.*$pkg|START.*$pkg|STOP.*$pkg" | head -8 | tee -a "$out/probe.log"
step 08-check "cmd jobscheduler run -f $pkg 1"
step 09-boot "am broadcast -a android.intent.action.BOOT_COMPLETED -n $pkg/.ReminderReceiver"
step 10-join "am start -W -n $pkg/.JoinActivity -d '${r}join%3B1%3B%3B%3B8%3B0%3B1764068400000' --es tag reminder-1-8-0"
step 11-tap "am start -W -n $pkg/.FlectarActivity -d '${r}open%3B1%3B%3B'"
adb shell "o=\$(stat -c %u:%g $d); echo '{\"look\":\"material\"}' > $d/look.json; chown \$o $d/look.json; restorecon $d/look.json"
read_state after
step 12-material "am start -W $main"; adb shell "grep -o 'libflectar[a-z_]*.so' /proc/\$(pidof $pkg)/maps | sort -u" | tee -a "$out/probe.log"
grep -q "^OK (" "$out/tests.txt"
