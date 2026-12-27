#!/usr/bin/env bash
# phone-mem.sh <apk> <out> <mailbox.db.gz> : what the app has in memory on a phone with the made-up mailbox: the list, four messages, scrolled, in the background, back again
set -uo pipefail
out="$2"; mailbox="$3"; here="$(dirname "$0")"; source "$here/android-lib.sh"
density="$(adb shell wm density | tr -d '\r' | sed -n 's/.*: //p' | tail -1)"; note "API $(adb shell getprop ro.build.version.sdk | tr -d '\r'), $(adb shell wm size | tr -d '\r'), density $density, $(adb shell getprop ro.product.cpu.abilist | tr -d '\r')"
px() { echo $(($1 * density / 160)); }
mem() {
  local p; p="$(pid)"; adb shell dumpsys meminfo "$pkg" | tr -d '\r' > "$out/$1-meminfo.txt"; adb shell run-as "$pkg" cat "/proc/$p/smaps" | tr -d '\r' > "$out/$1-smaps.txt"
  note "$1"; sed -n '/Pss  Private/,/Objects/p' "$out/$1-meminfo.txt" | grep -E 'Native Heap|Dalvik Heap|Graphics|mtrack|Unknown|TOTAL|\.so mmap|Ashmem|Gfx' | head -14; python3 "$here/smaps.py" "$out/$1-smaps.txt"; python3 "$here/pages.py" "$out/$1-smaps.txt" | tee -a "$out/probe.log"; shot "$1"
  # Which pages of the library the process has: a number of 8 bytes for each.
  local range; range="$(grep -m1 'libflectar_mail_android.so' "$out/$1-smaps.txt" | cut -d' ' -f1)"; local from=$((16#${range%-*} / 4096)) to=$((16#${range#*-} / 4096))
  adb exec-out "dd if=/proc/$p/pagemap bs=8 skip=$from count=$((to - from)) 2> /dev/null" | gzip > "$out/$1-pagemap.gz"
}
switches() { adb shell "run-as $pkg sh -c 'cat /proc/$1/task/*/status'" | tr -d '\r' | awk '/^Name:/{n=$2" "$3} /^voluntary_ctxt/{s[n]+=$2} END{for(i in s) print s[i], i}' | sort -k2; }
rest() { # rest LABEL SECONDS
  local p; p="$(pid)"; switches "$p" > "$out/a"; adb shell cat "/proc/$p/stat" | cut -d' ' -f14,15 > "$out/ca"; sleep "$2"; switches "$p" > "$out/b"; adb shell cat "/proc/$p/stat" | cut -d' ' -f14,15 > "$out/cb"
  note "$1: $2 s at rest, processor ticks before $(cat "$out/ca") after $(cat "$out/cb")"; join -1 2 -2 2 <(awk '{print $1, $2"_"$3}' "$out/a" | sort -k2) <(awk '{print $1, $2"_"$3}' "$out/b" | sort -k2) | awk -v s="$2" '{d=$3-$2; t+=d; if(d>0) print "   ", d, $1} END{print "    wakeups a second:", t/s}'
}
adb root; sleep 4; adb wait-for-device; adb shell settings put global hide_error_dialogs 1; install_fresh "$1"; adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS
note "the first start"; launch; sleep 25; mem 00-first; stop
python3 - "$mailbox" "$out/seed.db" <<'PY'
import gzip, json, shutil, sqlite3, sys
with gzip.open(sys.argv[1]) as source, open(sys.argv[2], "wb") as target: shutil.copyfileobj(source, target)
con = sqlite3.connect(sys.argv[2]); con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps({"undoSendSeconds": 10, "theme": "light"}),)); con.commit(); con.close()
PY
adb push "$out/seed.db" /data/local/tmp/seed.db > /dev/null; adb shell "run-as $pkg sh -c 'rm -f files/data/flectar-mail.db-wal files/data/flectar-mail.db-shm; cp /data/local/tmp/seed.db files/data/flectar-mail.db'"; rm "$out/seed.db"; files
launch; sleep 30; mem 01-list; 
x="$(px 200)"; swipe() { adb shell input swipe "$x" "$(px 640)" "$x" "$(px 240)" 300; sleep 1; }
n=2
for y in 190 280 370 460; do
  adb shell input tap "$x" "$(px "$y")"; sleep 8; mem "0$n-message-$y"
  if ((y == 280)); then for _ in 1 2 3 4 5 6; do swipe; done; sleep 6; mem 0$n-scrolled; fi
  adb shell input keyevent KEYCODE_BACK; sleep 3; n=$((n + 1))
done
mem 06-list-again
for _ in $(seq 1 15); do swipe; done; sleep 6; mem 07-list-scrolled
adb shell input keyevent KEYCODE_HOME; sleep 15; mem 08-background-15s; sleep 60; mem 09-background-75s; 
start; sleep 10; mem 10-back
adb shell input tap "$x" "$(px 280)"; sleep 8; adb shell input keyevent KEYCODE_HOME; sleep 40; mem 11-background-with-message
adb logcat -d > "$out/logcat.txt"; grep -E 'FATAL|panicked' "$out/logcat.txt" | head; exit 0
