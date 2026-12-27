#!/usr/bin/env bash
# starts.sh <apks> <out> <mailbox.db.gz> <minutes at most> : the time of a start of each package in turns, with the page cache dropped and without, with the made-up mailbox
set -uo pipefail
apks="$1"; out="$2"; here="$(dirname "$0")"; source "$here/android-lib.sh"
adb root; sleep 4; adb wait-for-device; adb shell settings put global hide_error_dialogs 1
note "read ahead: $(adb shell 'for f in /sys/block/*/queue/read_ahead_kb; do echo $f $(cat $f); done' | tr -d '\r' | tr '\n' ' ')"
python3 - "$3" "$out/seed.db" <<'PY'
import gzip, json, shutil, sqlite3, sys
with gzip.open(sys.argv[1]) as source, open(sys.argv[2], "wb") as target: shutil.copyfileobj(source, target)
con = sqlite3.connect(sys.argv[2]); con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps({"undoSendSeconds": 10, "theme": "light"}),)); con.commit(); con.close()
PY
adb push "$out/seed.db" /data/local/tmp/seed.db > /dev/null; rm "$out/seed.db"
one() { # one VARIANT KIND
  [[ "$2" == cold ]] && adb shell 'sync; echo 3 > /proc/sys/vm/drop_caches'
  local t p; t="$(adb shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n "$pkg/.IconOrange" | tr -d '\r' | sed -n 's/^TotalTime: //p')"; sleep 2; p="$(pid)"
  echo "$1 $2 ${t:-none} $(adb shell cat "/proc/$p/stat" | cut -d' ' -f12) $(adb shell cat "/proc/$p/io" | tr -d '\r' | sed -n 's/^read_bytes: //p')" | tee -a "$out/starts"; stop
}
for round in 1 2; do
  order="usual order once"; ((round == 2)) && order="once order usual"
  for v in $order; do
    install_fresh "$apks/$v.apk"; adb shell pm grant "$pkg" android.permission.POST_NOTIFICATIONS; launch > /dev/null; sleep 12; stop
    adb shell "run-as $pkg sh -c 'rm -f files/data/flectar-mail.db-wal files/data/flectar-mail.db-shm; cp /data/local/tmp/seed.db files/data/flectar-mail.db'"; launch > /dev/null; sleep 12; stop
    for _ in 1 2 3 4 5; do one $v cold; one $v warm; done
  done
done
python3 - "$out/starts" <<'PY'
import collections, statistics as st, sys
d = collections.defaultdict(list)
for l in open(sys.argv[1]):
    v, k, *x = l.split()
    if len(x) == 3 and x[0] != "none": d[k, v].append([int(i) for i in x])
for k in ("cold", "warm"):
    for v in ("usual", "order", "once"):
        r = list(zip(*d[k, v]))
        if r: print(f"{k} {v:6} {st.median(r[0]):6.0f} ms ({min(r[0])} to {max(r[0])}), {st.median(r[1]):5.0f} waits for the disk, {st.median(r[2]) / 1e6:6.1f} MB read, {len(r[0])} starts")
PY
