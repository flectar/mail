#!/bin/bash
# The test app's Rust half as one library, made on Linux: only linking it needs Apple's SDK. ROOT=page leaves out what
# needs our own text input.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; target="$1"; mkdir -p "$PWD/lib"
cp "$here/../../Cargo.lock" "$here/app/Cargo.lock"
sed -i "/^path = /d; s#^\[lib\]\$#[lib]\npath = \"src/${ROOT:-lib}.rs\"#" "$here/app/Cargo.toml"
cd "$here/app"
cargo rustc --lib --target "$target" --target-dir "$RUNNER_TEMP/target" -- --print native-static-libs 2>&1 | tee "$RUNNER_TEMP/build.log"
cd - > /dev/null
sed -nE 's/.*native-static-libs: //p' "$RUNNER_TEMP/build.log" | tail -1 > "lib/$target.flags"
cp "$RUNNER_TEMP/target/$target/debug/libtyping.a" "lib/$target.a"
cat "lib/$target.flags"; ls -la lib
[ -s "lib/$target.flags" ]
