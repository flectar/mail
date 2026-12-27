#!/usr/bin/env bash
# record.sh <apk> <names.gz> <out> <mailbox.db.gz> : which functions of the library a phone calls, in the order of their first calls
# With PLAIN=1 the app stays as it is, does the same in one go, and each step's number is the count of its thread-local variables with a key.
set -uo pipefail
out="$3"; here="$(dirname "$0")"; source "$here/android-lib.sh"; names="$2"; plain="${PLAIN:-}"; D=/data/local/tmp/record
density="$(adb shell wm density | tr -d '\r' | sed -n 's/.*: //p' | tail -1)"; px() { echo $(($1 * density / 160)); }
adb root; sleep 4; adb wait-for-device; adb shell settings put global hide_error_dialogs 1; adb shell setenforce 0; adb logcat -G 16M
note "API $(adb shell getprop ro.build.version.sdk | tr -d '\r'), $(adb shell wm size | tr -d '\r'), density $density, SELinux $(adb shell getenforce | tr -d '\r'), $(adb shell cat /proc/meminfo | head -1 | tr -s ' ' | tr -d '\r')"
python3 "$here/table.py" "$2" functions | tee -a "$out/probe.log"; adb shell "mkdir -p $D && chmod 777 $D"
# The recorder needs a library of the real one's new name to be linked against. On the phone that is the app's own.
cc="$ANDROID_NDK_LATEST_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/x86_64-linux-android26-clang"
"$cc" -shared -fPIC -x c /dev/null -Wl,-soname,libflectar_real.so -o libflectar_real.so
"$cc" -O2 -Wall -shared -fPIC -Wl,-soname,librecord.so -Wl,-z,max-page-size=16384 -o record.so "$here/record.c" -L. -Wl,--no-as-needed -l:libflectar_real.so -llog || exit 1
install_fresh "$1"; adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS
if [[ -z "$plain" ]]; then
libs="$(dirname "$(adb shell "find /data/app -path '*$pkg*' -name libflectar_mail_android.so" | tr -d '\r' | head -1)")"; note "the app's libraries are in $libs"
adb shell "mv $libs/libflectar_mail_android.so $libs/libflectar_real.so"; adb push record.so "$libs/libflectar_mail_android.so" > /dev/null
adb shell "chown system:system $libs/*.so; chmod 755 $libs/*.so; chcon u:object_r:apk_data_file:s0 $libs/*.so; ls -l $libs" | tee -a "$out/probe.log"
fi
python3 - "$4" "$out/seed.db" <<'PY'
import gzip, json, shutil, sqlite3, sys
with gzip.open(sys.argv[1]) as source, open(sys.argv[2], "wb") as target: shutil.copyfileobj(source, target)
con = sqlite3.connect(sys.argv[2]); con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps({"undoSendSeconds": 10, "theme": "light"}),)); con.commit(); con.close()
PY
adb push "$out/seed.db" /data/local/tmp/seed.db > /dev/null; rm "$out/seed.db"
seed() { adb shell "run-as $pkg sh -c 'rm -f files/data/flectar-mail.db-wal files/data/flectar-mail.db-shm; cp /data/local/tmp/seed.db files/data/flectar-mail.db'"; }
calls() { [[ -n "$plain" ]] && { python3 "$here/keys.py" "$names" "$(pid)" libflectar_mail_android.so "$out/keys-${1:-start}" 2>> "$out/probe.log"; return; }; adb shell "od -An -tu4 -j12 -N4 $D/$(pid).calls 2> /dev/null" | tr -d ' \r'; }
mark() { set -- "${tag:-}$1"; local p; p="$(pid)"; echo "$(adb shell cut -d. -f1,2 /proc/uptime | cut -d' ' -f1 | tr -d '\r') ${p:-gone} $(calls "$1") $1" | tee -a "$out/marks"; shot "$1"; }
ours() { [[ "$(adb shell dumpsys window | grep mCurrentFocus)" == *"$pkg/"* ]]; }
front() {  # a tap must never reach another app
  ours && return
  note "our app isn't in front before: $*"; start; sleep 4
  ours || stop_probe "it doesn't come back"
}
typed() { front "typing $1"; adb shell input text "$1"; sleep "${2:-2}"; }
tap() { front "tap $1 $2"; adb shell input tap "$1" "$2"; sleep "${3:-3}"; }
back() { adb shell input keyevent KEYCODE_BACK; sleep 3; }
x="$(px 200)"; swipe() { front swipe; adb shell input swipe "$x" "$(px 640)" "$x" "$(px 240)" 300; sleep 1; }
end() { stop; [[ -n "$plain" ]] && return; local n; n="$(adb shell "ls -t $D | grep calls | head -1" | tr -d '\r')"; adb pull "$D/$n" "$out/$1.calls" > /dev/null; adb shell rm "$D/$n"; }
bar="$(adb shell dumpsys window displays | tr -d '\r' | grep -oE 'statusBars[^[]*(frame|mFrame)=\[0,0\]\[[0-9]+,[0-9]+' | head -1 | sed 's/.*,//')"; note "the status bar is ${bar:-not known, taken as 63} high"; bar="${bar:-63}"
adb logcat -c
adb push functions "$D/functions" > /dev/null
note "an empty profile"; launch; sleep 20; mark empty
[[ -n "$(pid)" && -n "$(calls)" ]] || { adb logcat -d | tail -4000 > "$out/logcat-at-stop.txt"; grep -E "flectar-record|FATAL|Fatal signal|avc:" "$out/logcat-at-stop.txt" | tail -40; stop_probe "the app doesn't run with the recorder"; }
tap 990 $((bar + 89)) 6; mark empty-settings; back; mark empty-back; tap 540 1168 6; mark empty-provider; back; end empty
seed; note "a mailbox"; launch; sleep 20; end start-first
walk() {
if [[ -z "$tag" || "$tag" == 1- ]]; then launch; fi; sleep 20; mark list; for _ in 1 2 3 4 5 6; do swipe; done; mark list-scrolled; for _ in 1 2 3 4 5 6 7 8; do adb shell input swipe "$x" "$(px 240)" "$x" "$(px 640)" 200; sleep 1; done; mark list-top
for y in 190 280 370; do tap "$x" "$(px "$y")" 8; mark "message-$y"; for _ in 1 2 3 4 5; do swipe; done; sleep 2; mark "message-$y-scrolled"; back; done
tap 700 $((bar + 78)) 4; mark search; typed sprint 5; mark search-found; tap "$x" "$(px 280)" 6; mark search-message; back; mark after-search
tap 412 2170 8; mark calendar; swipe; swipe; mark calendar-scrolled; tap 922 2170 6; mark contacts; tap 668 2170 6; mark files; tap 156 2170 4; mark mail
tap 74 $((bar + 78)) 4; mark sidebar; tap 300 2185 6; mark settings; swipe; swipe; mark settings-scrolled; back; mark after-settings
# Android gives a process 128 keys, and Rust takes one for each thread-local variable it uses. A day with all of this in one go needs more, so writing gets a process of its own.
away() { adb shell input keyevent KEYCODE_HOME; sleep 20; mark background; start; sleep 6; mark back-again; }
if [[ -z "$plain" ]]; then away; end day; launch; sleep 12; mark list-again; fi
tap 970 1954 6; mark compose; typed 'ana@example.org' 2; adb shell input keyevent KEYCODE_ENTER; sleep 1; mark compose-to; tap 540 1000 2; typed 'Hello%sfrom%sthe%sphone' 3; mark compose-text; tap 300 1900 1; tap 500 1900 1; tap 700 2050 2; mark compose-keys; back; mark compose-no-keys; back; mark compose-discard; tap 788 1426 4; mark after-compose
}
tag=; if [[ -n "$plain" ]]; then
  for round in $(seq "${ROUNDS:-1}"); do tag="$round-"; walk; away; tap 801 $((bar + 78)) 4; mark search-cleared; done
  adb logcat -d > "$out/logcat.txt"; grep -E "TLS keys|FATAL|Fatal signal" "$out/logcat.txt"; exit 0
fi
walk
end writing
for n in 1 2 3; do launch > /dev/null; sleep 8; end "start-$n"; done
adb logcat -d > "$out/logcat.txt"; grep -E "FATAL|panicked" "$out/logcat.txt" | head -3
python3 "$here/said.py" "$out"
