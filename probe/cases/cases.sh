#!/usr/bin/env bash
# Slint 1.19.1's own cases on scrolling, swiping, pressing, keys and popups, with
# this branch's copy of Slint's core (mine) and with main's (main). Each case runs
# in a process of its own.
set -uo pipefail
mkdir -p out; W=$(mktemp -d); failed=0
cat > "$W/deps-only" <<'WRAP'
#!/usr/bin/env bash
case "${CARGO_PKG_NAME:-}" in
  flectar-*|blitz-*|stylo*|jmap-client|spellbook) echo "skipped $CARGO_PKG_NAME" >&2; exit 1 ;;
esac
exec "$@"
WRAP
chmod +x "$W/deps-only"
one() { f=out/$3-${2//:/_}; if timeout 60 "$1" "$2" --exact --nocapture > "$f" 2>&1; then r=ok; rm -f "$f"; else r=FAILED; fi; echo "$2 $r"; }
export -f one
for core in mine main; do
  if [ "$core" = main ]; then
    git checkout -q HEAD^ -- crates/i-slint-core crates/i-slint-backend-winit
    find crates/i-slint-core crates/i-slint-backend-winit -name '*.rs' -exec touch {} +
  fi
  s=$SECONDS
  RUSTC_WRAPPER=$W/deps-only cargo build -j 4 --locked -p flectar-mail --test composer_scrolling --keep-going \
    --message-format=json > "$W/deps.json" 2> "out/deps-$core.log"
  externs=()
  for c in slint i_slint_core; do
    l=$(jq -r --arg n "$c" 'select(.reason == "compiler-artifact" and .target.name == $n) | .filenames[] | select(endswith(".rlib"))' "$W/deps.json" | tail -n 1)
    [ -f "$l" ] || { echo "no library for $c"; tail -n 60 "out/deps-$core.log"; exit 1; }
    externs+=(--extern "$c=$l")
  done
  folders=(); while read -r d; do folders+=(-L "dependency=$d"); done < <(jq -r 'select(.reason == "compiler-artifact") | .filenames[]' "$W/deps.json" | xargs -r -d '\n' dirname | sort -u)
  echo "$core: libraries $((SECONDS - s)) s"; s=$SECONDS
  export CARGO_MANIFEST_DIR=$PWD CARGO_PKG_NAME=flectar-mail
  for p in 0 1 2 3; do
    CARGO_CRATE_NAME=slint_cases_$p rustc --crate-name "slint_cases_$p" --edition=2024 "probe/cases/slint_cases_$p.rs" --test \
      -C debuginfo=0 -C opt-level=0 -C codegen-units=4 "${folders[@]}" "${externs[@]}" -o "$W/$core-$p" > "out/build-$core-$p.log" 2>&1 &
  done
  wait
  : > "out/results-$core"
  for p in 0 1 2 3; do
    [ -x "$W/$core-$p" ] || { echo "$core part $p doesn't build"; grep -E '^error' -A6 "out/build-$core-$p.log" | head -60; failed=1; continue; }
    "$W/$core-$p" --list 2>/dev/null | sed -n 's/: test$//p' | xargs -P 4 -I{} bash -c 'one "$0" "$1" "$2"' "$W/$core-$p" {} "$core" >> "out/results-$core"
  done
  sort -o "out/results-$core" "out/results-$core"
  echo "$core: $(grep -c ' ok$' "out/results-$core") ok, $(grep -c FAILED "out/results-$core") failed, $((SECONDS - s)) s"
  grep FAILED "out/results-$core"
done
if diff out/results-main out/results-mine; then echo "the same with both"; else failed=1; fi
exit $failed
