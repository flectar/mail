#!/usr/bin/env bash
# each.sh WHICH COMMAND: runs a command on some of the commits since $BASE, by their numbers, and says which fail.
set -uo pipefail
which=" $1 "; shift
probe="$RUNNER_TEMP/probe"; cp -r .probe "$probe"
failed=0; n=0
for commit in $(git rev-list --reverse "$BASE..HEAD^"); do
  n=$((n + 1))
  [[ "$which" == *" $n "* ]] || continue
  rm -rf .probe; git checkout -q -f "$commit"
  touch build.rs crates/flectar-mail-core/build.rs
  begun=$SECONDS
  if PROBE="$probe" bash -c "$*" > log 2>&1; then
    state=ok
  else
    state=FAILED; failed=1
    grep -A14 '^error\|^warning' log | head -100
    tail -n 5 log
  fi
  echo "=== $n $(git log -1 --format=%s): $state, $((SECONDS - begun)) s"
  rm -f log
done
exit "$failed"
