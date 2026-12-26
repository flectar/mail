#!/usr/bin/env bash
# Runs interface tests on a GitHub runner without building the app, only the
# libraries and the core. probe/tests.txt names them, one a line, as "test" or
# "test version". A version is a folder in probe/versions with files that take the
# place of the branch's own for that test. Everything the tests say goes to out/.
# A test that uses the app itself (flectar_mail) can't be built this way.
set -uo pipefail
mkdir -p out; W=$(mktemp -d); failed=0
# Cargo stops at the app and its HTML engine, and goes on with the rest.
cat > "$W/deps-only" <<'WRAP'
#!/usr/bin/env bash
case "${CARGO_PKG_NAME:-}" in
  flectar-mail|blitz-*|stylo*) echo "skipped $CARGO_PKG_NAME" >&2; exit 1 ;;
esac
exec "$@"
WRAP
chmod +x "$W/deps-only"
s=$SECONDS
RUSTC_WRAPPER=$W/deps-only cargo build -j 4 --locked --workspace --test composer_scrolling --keep-going \
  --message-format=json > "$W/deps.json" 2> out/deps.log
externs=()
for c in slint i_slint_core i_slint_common flectar_mail_core ${CRATES:-}; do
  l=$(jq -r --arg n "$c" 'select(.reason == "compiler-artifact" and .target.name == $n) | .filenames[] | select(endswith(".rlib"))' "$W/deps.json" | tail -n 1)
  [ -f "$l" ] || { echo "no library for $c"; tail -n 40 out/deps.log; exit 1; }
  externs+=(--extern "$c=$l")
done
folders=(); while read -r d; do folders+=(-L "dependency=$d"); done < <(jq -r 'select(.reason == "compiler-artifact") | .filenames[]' "$W/deps.json" | xargs -r -d '\n' dirname | sort -u)
echo "libraries: $((SECONDS - s)) s"
export CARGO_MANIFEST_DIR=$PWD CARGO_PKG_NAME=flectar-mail
build() { # compiler test program [option...]
  local tool=$1 test=$2 program=$3; shift 3
  CARGO_CRATE_NAME=$test "$tool" --crate-name "$test" --edition=2024 "tests/$test.rs" --test \
    -C debuginfo=0 -C opt-level=0 -C codegen-units=4 "$@" "${folders[@]}" "${externs[@]}" -o "$program"
}
while read -r test version; do
  [ -n "$test" ] || continue
  name=$test${version:+-$version}; s=$SECONDS
  if [ -n "$version" ]; then cp -r "probe/versions/$version/." .; fi
  if build rustc "$test" "$W/program" > "out/$name.build" 2>&1; then
    timeout 300 "$W/program" --nocapture --test-threads=1 > "out/$name.txt" 2>&1; e=$?
    grep -E "^test result|panicked|FAILED" "out/$name.txt" | sort -u | head -20
  else
    e=1; head -40 "out/$name.build"
  fi
  if [ -z "$version" ]; then
    build clippy-driver "$test" "$W/lint.rmeta" -D warnings --emit=metadata > "out/$name.clippy" 2>&1 || { e="$e, clippy too"; head -40 "out/$name.clippy"; }
    [ "$e" = 0 ] || failed=1
  else
    git checkout -q -- $(cd "probe/versions/$version" && find . -type f)
  fi
  echo "=== $name: exit $e, $((SECONDS - s)) s"
done < probe/tests.txt
exit $failed
