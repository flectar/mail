#!/usr/bin/env bash
# rate.sh FOLDER API: the refresh rate that each way of asking brings, and what
# the app does at rest afterwards. The test has to fail for each counter-check.
set -u
apks=$1 api=$2 bad=0
say() { printf '%s\n' "$*" | tee -a rate.txt; }
id_of() { [ "$1" = plain ] && echo com.flectar.mail || echo "com.flectar.mail.rate.$1"; }
# One app at a time, for the emulator's disk is small. A busy emulator may refuse the first try.
install() {
  for _ in 1 2 3; do adb install -r -t -g "$apks/$1.apk" > install.log 2>&1 && return 0; sleep 5; done
  say "$1 isn't installed: $(tr '\n' ' ' < install.log) $(adb shell df -h /data | tail -n 1)"; return 1
}
remove() { adb uninstall "$(id_of "$1").test" >/dev/null 2>&1; adb uninstall "$(id_of "$1")" >/dev/null 2>&1; }
instrument() { # way [arguments]
  local way=$1; shift
  if ! install "app-$way" || ! install "test-$way"; then return 2; fi
  adb shell am instrument -w "$@" "$(id_of "$way").test/androidx.test.runner.AndroidJUnitRunner" > "out-$way.txt" 2>&1
  tail -n 25 "out-$way.txt"
  grep -q '^OK (' "out-$way.txt"
}
adb logcat -c
only=(-e class com.flectar.mail.RefreshRateTest)
if instrument plain "${only[@]}"; then say "PASS the test, API $api"; else say "FAIL the test, API $api: $(grep -m1 AssertionError out-plain.txt)"; bad=1; fi
adb logcat -d -s FlectarRate RustStdoutStderr slint > log-plain.txt
adb exec-out screencap -p > after-plain.png
remove plain
for check in "never|a moving finger, round 1" "stays|at rest again, round 1" "noglide|a page that glides"; do
  way=${check%%|*} words=${check#*|}
  if instrument "$way" "${only[@]}"; then say "FAIL the test doesn't notice: $way"; bad=1
  elif grep -q "AssertionError: $words" "out-$way.txt"; then say "PASS the test notices: $way, $(grep -m1 AssertionError "out-$way.txt")"
  else say "FAIL for another reason: $way, $(grep -m1 Error "out-$way.txt")"; bad=1; fi
  remove "$way"
done
size=$(adb shell wm size | tail -n 1 | grep -oE '[0-9]+x[0-9]+'); w=${size%x*} h=${size#*x}
switches() { adb shell "run-as $1 sh -c 'cat /proc/$2/task/*/status'" | tr -d '\r' | awk '/^Name:/ {$1=""; n=$0} /^voluntary/ {print n "=" $2}' | sort; }
preferred() { adb shell dumpsys window windows | grep -o 'preferredRefreshRate=[0-9.]*' | sort -u | tr '\n' ' '; }
surface() { adb shell dumpsys SurfaceFlinger | tr -d '\r' | grep -A1 'com.flectar.mail.FlectarActivity' | grep -oE '[0-9.]+ *(Hz|fps)? +(Gte|Default|ExactOrMultiple)' | sort -u | tr '\n' ' '; }
layers() { adb shell dumpsys SurfaceFlinger --list | tr -d '\r' | grep -oE "[^ {]*$1/com.flectar.mail.FlectarActivity#[0-9]+" | sort -u; }
for way in window norate window norate; do
  id=$(id_of $way); install "app-$way" || { bad=1; continue; }
  adb shell am start -W -n "$id/com.flectar.mail.FlectarActivity" >/dev/null; sleep 25; pid=$(adb shell pidof "$id" | tr -d '\r')
  for round in 1 2; do
    adb shell input swipe $((w / 2)) $((h * 3 / 5)) $((w / 2)) $((h * 2 / 5)) 2000; sleep 5
    switches "$id" "$pid" > s0
    for part in 1 2 3; do sleep 8; switches "$id" "$pid" > s$part; done
    say "$way, rest $round, times the event loop woke in three parts of 8 s: $(for n in 0 1 2 3; do grep android_main s$n | cut -d= -f2; done | awk 'NR>1 {printf "%d ", $1-l} {l=$1}')and the main thread: $(for n in 0 1 2 3; do grep -m1 "$(echo $id | tail -c 16)" s$n | cut -d= -f2; done | awk 'NR>1 {printf "%d ", $1-l} {l=$1}')"
  done
  remove $way
done
if [ "$api" = 36 ]; then
  if instrument plain; then say "PASS every instrumented test, $(grep '^OK' out-plain.txt)"; else say "FAIL an instrumented test"; bad=1; fi
fi
exit $bad
