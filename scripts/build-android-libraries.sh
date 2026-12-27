#!/usr/bin/env bash
# Builds what the Android package loads into <jni folder>:
#
#   libflectar_mail_android.so       the app in Flectar Mail's own look
#   libflectar_mail_android_look.so  the app again, in the Material look
#   libflectar_mail_entry.so         what NativeActivity starts, which passes
#                                    the start on to the one of the two that
#                                    FlectarApplication loaded
#
# See "The system's look in the downloads" in docs/design-system.md. The
# caller exports the NDK's compiler and linker for Cargo. Release libraries
# for arm64 unless told otherwise.
set -euo pipefail

usage() {
  printf 'Usage: %s <NDK toolchain bin folder> <jni folder> [--target <Rust target>] [--debug]\n' "$0" >&2
  exit 1
}
(($# >= 2)) || usage
toolchain="$1"
jni_dir="$2"
shift 2
target=aarch64-linux-android
profile=release
while (($#)); do
  case "$1" in
    --target)
      (($# >= 2)) || usage
      target="$2"
      shift 2
      ;;
    --debug)
      profile=debug
      shift
      ;;
    *) usage ;;
  esac
done
project_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
built="${CARGO_TARGET_DIR:-$project_dir/target}/$target/$profile/libflectar_mail_android.so"

# The functions the app uses lie next to each other in a release, so that a
# phone keeps less of the library in memory.
if [[ "$profile" == release ]]; then
  linker="CARGO_TARGET_$(tr 'a-z-' 'A-Z_' <<< "$target")_LINKER"
  export FLECTAR_LINK_WITH="${!linker:-$toolchain/${target}26-clang}"
  export "$linker=$project_dir/scripts/link-in-order.py"
fi

build() {
  local arguments=(--locked --manifest-path "$project_dir/platform/android/Cargo.toml"
    --target "$target" --lib)
  if [[ "$profile" == release ]]; then arguments+=(--release); fi
  cargo build "${arguments[@]}" "$@"
}

mkdir -p "$jni_dir"
# Both builds write the same file, so each is copied before the next runs.
build
cp "$built" "$jni_dir/libflectar_mail_android.so"
build --features look-material
cp "$built" "$jni_dir/libflectar_mail_android_look.so"

# The NDK names its compilers by target and the oldest Android the app runs
# on (minSdk).
"$toolchain/${target}26-clang" \
  -shared -fPIC -O2 -s -Wall -Wextra -Werror -fvisibility=hidden \
  -Wl,-soname,libflectar_mail_entry.so \
  -Wl,-z,max-page-size=16384 \
  -Wl,-z,defs \
  -o "$jni_dir/libflectar_mail_entry.so" \
  "$project_dir/platform/android/entry.c" \
  -ldl -llog
