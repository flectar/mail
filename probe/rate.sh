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
  else say "FAIL for another reason: $way, $(grep -m1 AssertionError "out-$way.txt")"; bad=1; fi
  remove "$way"
done
for n in 1 2 3 4 5 6; do
  adb logcat -c
  if instrument plain "${only[@]}"; then say "PASS again $n, $(grep -m1 '^Time' out-plain.txt)"; else
    say "FAIL again $n: $(grep -m1 AssertionError out-plain.txt)"; bad=1
    adb logcat -d > "log-again-$n.txt"; cp out-plain.txt "out-again-$n.txt"
  fi
  remove plain
done
if [ "$api" = 36 ]; then
  if instrument plain; then say "PASS every instrumented test, $(grep '^OK' out-plain.txt)"; else say "FAIL an instrumented test"; bad=1; fi
fi
exit $bad
