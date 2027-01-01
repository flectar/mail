# The test of the Mac's frames, without the app: first with the mend, then with main's two files.
set -uo pipefail
mkdir -p out; W=$(mktemp -d); T=redraws_on_a_mac
cat > "$W/deps-only" <<'WRAP'
#!/bin/bash
case "${CARGO_PKG_NAME:-}" in flectar-mail|blitz-*|stylo*) echo "skipped $CARGO_PKG_NAME" >&2; exit 1 ;; esac
exec "$@"
WRAP
chmod +x "$W/deps-only"
one() {
  RUSTC_WRAPPER=$W/deps-only cargo build -j 3 --locked --workspace --test $T --keep-going --message-format=json > "$W/deps.json" 2> out/deps-$1.log
  l=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "slint") | .filenames[] | select(endswith(".rlib"))' "$W/deps.json" | tail -n 1)
  [ -f "$l" ] || { echo "no library"; tail -40 out/deps-$1.log; return 9; }
  folders=(); while read -r d; do folders+=(-L "dependency=$d"); done < <(jq -r 'select(.reason == "compiler-artifact") | .filenames[]' "$W/deps.json" | sed 's|/[^/]*$||' | sort -u)
  jq -r 'select(.reason == "build-script-executed") | .linked_paths[]' "$W/deps.json" | sort -u | while read -r p; do echo "$p"; done > "$W/linked"; while read -r p; do folders+=(-L "$p"); done < "$W/linked"
  CARGO_MANIFEST_DIR=$PWD CARGO_PKG_NAME=flectar-mail CARGO_CRATE_NAME=$T rustc --crate-name $T --edition=2024 tests/$T.rs -C debuginfo=0 "${folders[@]}" --extern "slint=$l" -o "$W/$1" > out/build-$1.txt 2>&1 || { tail -40 out/build-$1.txt; return 9; }
  "$W/$1" > out/$1.txt 2>&1 & p=$!; ( sleep 60; kill -9 $p 2>/dev/null ) & wait $p; e=$?; tail -5 out/$1.txt; echo "=== $1: exit $e"; return $e
}
one mended; a=$?
git show $BASE:crates/i-slint-backend-winit/winitwindowadapter.rs > crates/i-slint-backend-winit/winitwindowadapter.rs
git show $BASE:crates/i-slint-backend-winit/frame_throttle/apple_display_link.rs > crates/i-slint-backend-winit/frame_throttle/apple_display_link.rs
git diff --stat; one without; b=$?
[ $a = 0 ] && [ $b != 0 ] && [ $b != 9 ]
