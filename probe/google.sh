#!/usr/bin/env bash
# google.sh <apks> <out> : how far signing in with Google and the scanner get, with the whole Java and with the release's
set -uo pipefail
apks="$1"; out="$2"; here="$(dirname "$0")"; source "$here/android-lib.sh"
note "Play services $(adb shell dumpsys package com.google.android.gms | tr -d '\r' | sed -n 's/.*versionName=//p' | head -1), store $(adb shell dumpsys package com.android.vending | tr -d '\r' | sed -n 's/.*versionName=//p' | head -1)"
sleep 60  # Google's services bring themselves up to date after the first start
for v in debug shrunk debug shrunk; do
  t=$((${n:-0} + 1)); n=$t; adb uninstall $pkg.test > /dev/null 2>&1; install_fresh "$apks/$v.apk"; adb install "$apks/$v-google.apk" > /dev/null; adb shell "rm -f /data/local/tmp/*.png"; adb logcat -c; note "$t $v"
  adb shell am instrument -w -r -e class com.flectar.mail.GoogleProbe $pkg.test/androidx.test.runner.AndroidJUnitRunner | tr -d '\r' > "$out/$t-$v.txt"; grep -E "^OK|FAILURES|INSTRUMENTATION_FAILED|shortMsg|stack=" "$out/$t-$v.txt" | tee -a "$out/probe.log"
  adb logcat -d > "$out/$t-$v-logcat.txt"; grep -E "google-probe|FATAL|ClassNotFound|NoSuchMethod|NoClassDef|MlKit|Barcode|OptionalModule|ModuleInstall" "$out/$t-$v-logcat.txt" | cut -c1-330 | head -40 | tee -a "$out/probe.log"
  mkdir -p "$out/$t-$v"; adb pull /data/local/tmp "$out/$t-$v" > /dev/null
done
[ "$(grep -l "^OK (" "$out"/[1-4]-*.txt | wc -l)" = 4 ]
