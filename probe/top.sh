#!/usr/bin/env bash
# top.sh <the arguments of forms.sh>
#
# On a running emulator: scrolls the page of each tab away from its top and taps the tab, upright and with the
# phone held sideways, and looks whether the page is as it was. forms.sh has the setup and the helpers.
source <(sed '/^if \[\[ "\$look" == own \]\]; then$/,$d' "$(dirname "$0")/forms.sh") "$@"

# The events are made for today.
((10#$(date -u +%H%M) < 2310)) || { note "FAIL: the day may change before the end"; failed=1; }
# Twelve events today and two on each of the next twenty days, so that the day's list and the agenda scroll.
events() {
  local name=files/data/flectar-calendar.db
  # The app makes the file as the calendar opens for the first time.
  part "events for the calendar"; press 01-tab Calendar -1 5 0; shot 01-calendar; stop
  adb shell run-as "$pkg" ls -la files/data | tr -d '\r' | sed 's/^/     /'
  adb exec-out run-as "$pkg" cat "$name" > "$out/calendar.db"
  adb exec-out run-as "$pkg" cat "$name-wal" > "$out/calendar.db-wal"
  note "$(stat -c '%s bytes' "$out/calendar.db") and $(stat -c '%s bytes' "$out/calendar.db-wal") of the calendar"
  python3 - "$out/calendar.db" <<'PY'
import datetime, sqlite3, sys
con = sqlite3.connect(sys.argv[1])
today = datetime.datetime.now(datetime.timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
times = [today + datetime.timedelta(hours=8 + n) for n in range(12)]
times += [today + datetime.timedelta(days=1 + n // 2, hours=9 + 4 * (n % 2)) for n in range(40)]
for n, start in enumerate(times):
    at = int(start.timestamp()) * 1000  # the app counts in milliseconds
    con.execute("INSERT INTO calendar_events (account_id, ical_uid, method, summary, organizer, is_local, starts_at, ends_at, status)"
                " VALUES (1, ?, 'REQUEST', ?, 'testuser@flectar.test', 1, ?, ?, 'CONFIRMED')", (f"probe-{n}", f"Lunch {n + 1}", at, at + 1800 * 1000))
con.commit()
con.execute("PRAGMA wal_checkpoint(TRUNCATE)")
print("events:", con.execute("SELECT count(*) FROM calendar_events").fetchone()[0])
con.close()
PY
  adb push "$out/calendar.db" /data/local/tmp/calendar.db >> "$out/install.log" 2>&1
  adb shell "run-as $pkg sh -c 'rm -f $name-wal $name-shm; cp /data/local/tmp/calendar.db $name'"
  rm -f "$out"/calendar.db*
}
events 2>&1 | tee -a "$out/probe.log"

same() { ! differ "$@"; }
# The bars go as a finger scrolls down, and come back for one that scrolls up a little.
returns() { # returns <picture> <tab> <what> [dp]
  shot "$1-top"
  for _ in 1 2 3; do scroll "${4:-400}"; done
  shot "$1-down"
  check "$3 scrolls" differ "$1-top" "$1-down"
  scroll -60
  press "$1-bars" "$2" -1 0.1 0; shot "$1-gliding"; sleep 2; shot "$1-back"
  check "a tap on $2 takes $3 back to its top" same "$1-top" "$1-back"
}

# The app opens with the tab that was open last.
part "the list of mail"; press 10-tab Mail -1 2 0
returns 10 Mail "the list of mail"
press 11-again Mail -1 2 0; shot 11-again
check "another tap leaves it there" same 10-top 11-again
turned 1; returns 12 Mail "the list of mail sideways" 110
turned 0

part "the calendar"
press 20-tab Calendar -1 3 0; press 20-view Month 1 2 0
returns 21 Calendar "the month with its day" 200
turned 1; returns 22 Calendar "the month sideways" 110
turned 0; shot 23-view
# The day's own heading says Agenda too, so the button is found by its row, 87 dp below the app's top in every look.
adb shell input tap "$(px $((wide * 47 / 100)))" "$((top + $(px 87)))"; sleep 2
shot 23-agenda
check "the agenda is there" has 23-agenda "Local time"
check "the events are there" has 23-agenda Lunch
returns 24 Calendar "the agenda"

part "files and contacts"
press 30-tab Files -1 3 0; returns 31 Files "the list of files"
press 32-tab Contacts -1 3 0; shot 32-contacts

adb logcat -d > "$out/logcat.txt"
check "no crash of the app" bash -c "! grep -E 'FATAL EXCEPTION|UnsatisfiedLinkError|panicked at|name: .*>>> com.flectar' '$out/logcat.txt'"
rm -f "$out/scrolling.png" "$out/at-home.png"
note "done, failed=$failed"
exit "$failed"
