# android-lib.sh: what the Android probes share. Source it with `out` set.
# shellcheck shell=bash
pkg=com.flectar.mail
failed=0
mkdir -p "$out"

note() { echo "== $*" | tee -a "$out/probe.log"; }
check() {
  local what="$1"
  shift
  if "$@"; then note "PASS: $what"; else note "FAIL: $what"; failed=1; fi
}
# The probe can't go on. It stops here rather than fail each step after.
stop_probe() {
  note "STOP: $*"
  adb logcat -d > "$out/logcat-at-stop.txt" 2> /dev/null
  exit 2
}
pid() { adb shell pidof "$pkg" | tr -d '\r'; }
maps() { adb shell run-as "$pkg" cat "/proc/$(pid)/maps" 2> /dev/null | tr -d '\r'; }
# How many mappings of a library the app's process has.
loaded() { maps | grep -c "/$1\$" || true; }
# The look the app's process runs, by the library it has loaded.
runs() {
  local all own material
  all="$(maps)"
  own="$(grep -c '/libflectar_mail_android\.so$' <<< "$all" || true)"
  material="$(grep -c '/libflectar_mail_android_look\.so$' <<< "$all" || true)"
  if ((own > 0 && material == 0)); then
    echo own
  elif ((material > 0 && own == 0)); then
    echo material
  elif ((own > 0)); then
    echo both
  else
    echo none
  fi
}
own() { [[ "$(runs)" == own ]]; }
material() { [[ "$(runs)" == material ]]; }

# Start the app and wait until its window is drawn.
launch() {
  adb shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER \
    -n "$pkg/.IconOrange" 2>&1 | tr -d '\r' | tee -a "$out/launch.log"
}
# Start the app without waiting for its window.
start() {
  adb shell am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER \
    -n "$pkg/.IconOrange" 2>&1 | tr -d '\r' >> "$out/launch.log"
}
stop() {
  adb shell am force-stop "$pkg"
  sleep 2
}
gone() {
  for _ in $(seq 1 40); do
    [[ -z "$(pid)" ]] && return 0
    sleep 0.5
  done
  return 1
}
# Back until the window is closed, which takes a press for each screen.
close_window() {
  for _ in 1 2 3; do
    adb shell input keyevent KEYCODE_BACK
    sleep 4
    if ! adb shell dumpsys activity activities | grep -q "ActivityRecord.* $pkg/"; then
      return 0
    fi
  done
  return 1
}

# Install an APK where none is, so that one signed with another key installs
# too. The app then starts as new.
install_fresh() {
  local result
  adb uninstall "$pkg" > /dev/null 2>&1 || true
  result="$(adb install "$1" 2>&1)"
  echo "$1: $result" >> "$out/install.log"
  [[ "$result" == *Success* ]] || stop_probe "$1 didn't install: $result"
}

saved() { adb shell run-as "$pkg" cat files/data/look.json 2> /dev/null | tr -d '\r'; }
# Save the look to start in where Settings does, and read it back: every step
# after a look that wasn't saved would say nothing. The device's adb decides
# which way works. Its exec-in delivered nothing on API 26, where the command
# never got what was piped to it.
save_look() {
  local want="{\"look\":\"$1\"}" way found
  printf '%s\n' "$want" > "$out/look.json"
  adb shell run-as "$pkg" mkdir -p files/data
  for way in echo stdin copy; do
    case "$way" in
      echo)
        # For run-as's shell: echo "{\"look\":\"material\"}" > files/data/look.json
        adb shell "run-as $pkg sh -c 'echo \"{\\\"look\\\":\\\"$1\\\"}\" > files/data/look.json'"
        ;;
      stdin)
        adb shell "run-as $pkg sh -c 'cat > files/data/look.json'" < "$out/look.json"
        ;;
      copy)
        adb push "$out/look.json" /data/local/tmp/flectar-look.json
        adb shell "run-as $pkg cp /data/local/tmp/flectar-look.json files/data/look.json"
        ;;
    esac >> "$out/save.log" 2>&1
    found="$(saved)"
    if [[ "$found" == "$want" ]]; then
      if [[ "$way" != "${saved_by:-}" ]]; then
        saved_by="$way"
        note "the look is saved by: $way"
      fi
      return 0
    fi
    echo "save_look $1 by $way: found '$found'" >> "$out/save.log"
  done
  adb shell run-as "$pkg" ls -la files files/data >> "$out/save.log" 2>&1
  stop_probe "the look $1 could not be saved (save.log)"
}
# No saved look and no guard, as on a device where Settings never chose.
clear_look() {
  adb shell run-as "$pkg" rm -f files/data/look.json files/data/look.guard
  [[ -z "$(saved)" ]] || stop_probe "the saved look could not be removed"
}

guard() {
  adb shell "run-as $pkg sh -c 'test -e files/data/look.guard && echo there'" 2> /dev/null |
    tr -d '\r' | grep -q there
}
no_guard() { ! guard; }
# Wait up to $1 seconds for the guard to be there (or to be gone, with "gone").
wait_guard() {
  local seconds="$1" want="${2:-there}" deadline
  deadline=$((SECONDS + seconds))
  while ((SECONDS < deadline)); do
    if [[ "$want" == there ]]; then guard && return 0; else guard || return 0; fi
    sleep 0.2
  done
  return 1
}
# A start in the Material look is over once its guard is gone. Ending the app
# before that is a start that didn't finish, which takes the choice back.
finished() { wait_guard 40 gone; }

shot() { adb exec-out screencap -p > "$out/$1.png"; }
files() {
  adb shell run-as "$pkg" ls -la files/data 2>&1 | tr -d '\r' | sed 's/^/     /' | tee -a "$out/probe.log"
}
