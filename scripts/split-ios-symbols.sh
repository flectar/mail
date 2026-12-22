#!/usr/bin/env bash
# Move the symbols of an iOS release build into a dSYM: write the dSYM from
# the linked binary, then strip the binary as the release profile in
# Cargo.toml asks. The build links with CARGO_PROFILE_RELEASE_STRIP=none, or
# the names would be gone before the dSYM is written.
#
# Usage: scripts/split-ios-symbols.sh program|library BINARY DSYM
#        scripts/split-ios-symbols.sh check
#
# The dSYM gives crash reports the names of functions. It holds files and
# line numbers too when the build asks for them (CARGO_PROFILE_RELEASE_DEBUG).
# `check` only tries the tool that strips, before a build that takes hours.
set -euo pipefail

usage='Usage: split-ios-symbols.sh program|library BINARY DSYM, or check'

# What rustc runs for `strip = "symbols"`, which leaves a library the symbols
# it exports. Its own library is in a folder that only rustup's programs know.
strip_symbols() {
  local sysroot host
  sysroot="$(rustc --print sysroot)"
  host="$(rustc --print host-tuple)"
  DYLD_FALLBACK_LIBRARY_PATH="$sysroot/lib" "$sysroot/lib/rustlib/$host/bin/rust-objcopy" "$@"
}

case "${1:-}" in
  check)
    strip_symbols --version >/dev/null
    exit 0
    ;;
  program) strip_option=--strip-all ;;
  library) strip_option=--discard-all ;;
  *)
    printf '%s\n' "$usage" >&2
    exit 2
    ;;
esac
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd -P)"
binary="${2:?$usage}"
dsym="${3:?$usage}"

rm -rf "$dsym"
mkdir -p "$(dirname -- "$dsym")"
dsymutil "$binary" -o "$dsym"
symbols="$dsym/Contents/Resources/DWARF/$(basename -- "$binary")"

if ! nm "$symbols" | awk '$2 == "t" && /flectar_mail/ { found = 1 } END { exit !found }'; then
  printf '%s names none of the functions in the app.\n' "$dsym" >&2
  exit 1
fi
case "${CARGO_PROFILE_RELEASE_DEBUG:-none}" in
  none | false | 0) ;;
  *)
    if ! dwarfdump --show-sources "$symbols" |
      awk -v source="$project_dir/src/" 'index($0, source) == 1 { found = 1 } END { exit !found }'; then
      printf '%s has no line tables of the app, and the build asks for them.\n' "$dsym" >&2
      exit 1
    fi
    ;;
esac

strip_symbols "$strip_option" "$binary"

# Crash reports find the dSYM by the build's UUID, which both must share.
built="$(dwarfdump --uuid "$binary" | awk '{print $2}' | sort)"
described="$(dwarfdump --uuid "$dsym" | awk '{print $2}' | sort)"
if [[ -z "$built" || "$built" != "$described" ]]; then
  printf 'The dSYM describes another build than the binary (%s, not %s).\n' \
    "${described:-nothing}" "${built:-nothing}" >&2
  exit 1
fi
