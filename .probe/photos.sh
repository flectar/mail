#!/bin/bash
# photos.sh "SCRIPT..." ARGS...: gets this Mac ready, then runs each script, whose results go to a folder of its name.
set -u
here="$(cd "$(dirname "$0")" && pwd)"
scripts="$1"; shift
# The runner's image turns transparency and motion off (configure-system.sh).
for key in reduceTransparency reduceMotion; do defaults write com.apple.universalaccess $key -bool false; done
killall universalaccessd cfprefsd Dock Finder ControlCenter SystemUIServer WindowManager 2>/dev/null
sleep 4
swiftc -O -swift-version 5 -suppress-warnings "$here/helper.swift" -o "$PWD/helper" || exit 1
gzip -dc "$here/bench.db.gz" > "$PWD/bench.db"
for script in $scripts; do
  export OUT="$PWD/results/${script%.py}"; mkdir -p "$OUT"
  cp helper bench.db results/
  echo "=== $script"
  python3 -u "$here/$script" "$@" 2>&1 | tee "$OUT/log.txt"
done
rm -rf results/helper results/bench.db results/app results/old results/beta
exit 0
