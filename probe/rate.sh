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
checks=(never stays noglide)
for way in "${checks[@]}"; do
  if instrument "$way" "${only[@]}"; then say "FAIL the test doesn't notice: $way"; bad=1
  elif grep -q '^FAILURES' "out-$way.txt"; then say "PASS the test notices: $way, $(grep -m1 AssertionError "out-$way.txt")"
  else say "FAIL no answer: $way"; bad=1; fi
  remove "$way"
done
size=$(adb shell wm size | tail -n 1 | grep -oE '[0-9]+x[0-9]+'); w=${size%x*} h=${size#*x}
switches() { adb shell "run-as $1 sh -c 'cat /proc/$2/task/*/status'" | tr -d '\r' | awk '/^Name:/ {$1=""; n=$0} /^voluntary/ {print n "=" $2}' | sort; }
preferred() { adb shell dumpsys window windows | grep -o 'preferredRefreshRate=[0-9.]*' | sort -u | tr '\n' ' '; }
surface() { adb shell dumpsys SurfaceFlinger | tr -d '\r' | grep -A1 'com.flectar.mail.FlectarActivity' | grep -oE '[0-9.]+ *(Hz|fps)? +(Gte|Default|ExactOrMultiple)' | sort -u | tr '\n' ' '; }
layers() { adb shell dumpsys SurfaceFlinger --list | tr -d '\r' | grep -oE "[^ {]*$1/com.flectar.mail.FlectarActivity#[0-9]+" | sort -u; }
for way in window throws never; do
  id=$(id_of $way); install "app-$way" || { bad=1; continue; }
  adb logcat -c
  adb shell am start -W -n "$id/com.flectar.mail.FlectarActivity" >/dev/null; sleep 25
  adb exec-out screencap -p > "$way.png"; pid=$(adb shell pidof "$id" | tr -d '\r'); layers "$id" > l1
  # The first pictures after the finger starts, three times. The change is among them.
  for round in 1 2 3; do
    for l in $(cat l1); do adb shell "dumpsys SurfaceFlinger --latency-clear '$l'" >/dev/null; done
    adb shell input swipe $((w / 2)) $((h * 3 / 5)) $((w / 2)) $((h * 2 / 5)) 3000 & sleep 2
    for l in $(cat l1); do echo "# $l"; adb shell "dumpsys SurfaceFlinger --latency '$l'"; done > "latency-$way-$round.txt"; wait; sleep 4
  done
  adb logcat -d -s FlectarRate slint > "log-$way.txt"; adb logcat -c
  adb shell input swipe $((w / 2)) $((h * 3 / 5)) $((w / 2)) $((h * 2 / 5)) 4000 & sleep 1.5
  during="$(preferred)surface $(surface)"; wait; sleep 5
  one=$(adb logcat -d -s FlectarRate slint); adb logcat -c
  say "$way, one touch: $(grep -c 'high ' <<<"$one") up, $(grep -c 'back ' <<<"$one") back, $(grep -c ' layout' <<<"$one") layouts, $(grep -o 'set in us [0-9]*' <<<"$one" | tr '\n' ' '), $(grep -c "can't be changed" <<<"$one") lines of failure"
  switches "$id" "$pid" > b; sleep 10; switches "$id" "$pid" > c; after="$(preferred)surface $(surface)"
  say "$way: asked during '$during' after '$after'"
  say "$way: threads that woke up in 10 s of rest: $(comm -13 b c | tr '\n' ' ')"
  adb logcat -c; for n in 1 2 3 4 5 6 7 8 9 10 11 12; do f=7; [ $((n % 2)) = 1 ] || f=3; adb shell input swipe $((w / 2)) $((h * f / 10)) $((w / 2)) $((h * (10 - f) / 10)) 300; done; sleep 5
  long=$(adb logcat -d -s FlectarRate); say "$way, a long scroll of 12 swipes: $(grep -c 'high ' <<<"$long") up, $(grep -c 'back ' <<<"$long") back, $(grep -c ' layout' <<<"$long") layouts"
  # Leaving the app with the finger just lifted takes the wish back too.
  adb shell input swipe $((w / 2)) $((h * 3 / 5)) $((w / 2)) $((h * 2 / 5)) 300; adb shell input keyevent KEYCODE_HOME; sleep 5
  say "$way: in the background '$(preferred)'"; away=$(preferred)
  adb shell am start -W -n "$id/com.flectar.mail.FlectarActivity" >/dev/null; sleep 3; layers "$id" > l2
  say "$way: layers $(tr '\n' ' ' < l1) then $(tr '\n' ' ' < l2)"
  case $way in window) want='preferredRefreshRate=120' ;; *) want='^surface *$' ;; esac
  if [[ $during =~ $want && $after != *120* && $away != *120* ]]; then say "PASS $way"; else say "FAIL $way"; bad=1; fi
  if [ $way = throws ]; then
    now=$(adb shell pidof "$id" | tr -d '\r')
    if [ -n "$pid" ] && [ "$now" = "$pid" ] && [ "$(grep -c "can't be changed" <<<"$one")" = 1 ]; then say "PASS the app goes on after a failed call, with one line"; else say "FAIL after a failed call, '$pid' '$now'"; bad=1; fi
  fi
  remove $way
done
python3 probe/gaps.py | tee -a rate.txt
if [ "$api" = 36 ]; then
  if instrument plain; then say "PASS every instrumented test, $(grep '^OK' out-plain.txt)"; else say "FAIL an instrumented test"; bad=1; fi
fi
exit $bad
