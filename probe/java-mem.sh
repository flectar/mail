#!/usr/bin/env bash
# java-mem.sh <apks> <out> : how Android runs each package and what its Java costs: after a normal installation, and once Android has compiled what the app used
set -uo pipefail
apks="$1"; out="$2"; here="$(dirname "$0")"; source "$here/android-lib.sh"
adb root; sleep 4; adb wait-for-device; adb shell settings put global hide_error_dialogs 1
note "API $(adb shell getprop ro.build.version.sdk | tr -d '\r'), $(adb shell getprop ro.product.cpu.abilist | tr -d '\r'); $(adb shell 'getprop | grep -E "dexopt|dalvik.vm.usejit|dex2oat-filter"' | tr -d '\r' | tr '\n' ' ')"
folder() { adb shell pm path "$pkg" | tr -d '\r' | sed -n 's/^package://p' | head -1 | xargs dirname; }
installed() { # installed LABEL
  local d; d="$(folder)"; adb shell "dumpsys package dexopt" | tr -d '\r' | sed -n "/\[$pkg\]/,/^  \[/p" | head -8 > "$out/$1-dexopt.txt"
  { cat "$out/$1-dexopt.txt"; adb shell "find $d -type f -exec ls -l {} + | awk '{print \$5, \$NF}'; du -sk $d; ls -l /data/misc/profiles/cur/0/$pkg /data/misc/profiles/ref/$pkg" 2>&1; } | tr -d '\r' | sed 's/^/    /' > "$out/$1-installed.txt"
}
one() { # one VARIANT STATE ROUND : a start whose memory is read after 15 s
  launch > /dev/null; sleep 15; local p l="$1-$2-$3"; p="$(pid)"; [ -n "$p" ] || { note "$l: the app is gone"; adb logcat -d | grep -A12 FATAL | head -30; return; }
  adb shell cat "/proc/$p/smaps" | tr -d '\r' > "$out/$l-smaps.txt"; adb shell dumpsys meminfo "$pkg" | tr -d '\r' > "$out/$l-meminfo.txt"; [ "$3" = 1 ] && shot "$l"
  python3 "$here/java.py" "$out/$l-smaps.txt" "$apks/$1.apk" "$1 $2 $3" | tee -a "$out/memory"
}
starts() { local t; for _ in 1 2 3 4; do stop; t="$(adb shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n "$pkg/.IconOrange" | tr -d '\r' | sed -n 's/^TotalTime: //p')"; echo "$1 $2 ${t:-none}" >> "$out/starts"; sleep 3; done; }
for round in 1 2 3 4; do
  case $round in 1|3) order="a b" ;; *) order="b a" ;; esac
  for v in $order; do
    install_fresh "$apks/$v.apk"; adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS; installed "$v-usual-$round"
    launch > /dev/null; sleep 10; stop; one $v usual $round; starts $v usual
    # What the app used so far goes into its profile, which Android otherwise writes by itself after a while.
    adb shell "kill -USR1 $(pid)"; sleep 3; stop; adb shell "cmd package compile -m speed-profile -f $pkg" | tr -d '\r' >> "$out/compile.log"
    installed "$v-compiled-$round"; one $v compiled $round; starts $v compiled; stop
  done
done
adb logcat -d > "$out/logcat.txt"; grep -E 'FATAL|panicked|ClassNotFound|NoSuchMethod|NoClassDef|VerifyError' "$out/logcat.txt" | grep -i "flectar\|AndroidRuntime" | head -20
for v in a b; do for s in usual compiled; do echo "== $v, $s"; cat "$out/$v-$s-1-installed.txt"; done; done | tee "$out/installed.txt"
python3 "$here/java.py" table "$out"
