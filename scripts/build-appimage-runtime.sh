#!/usr/bin/env bash
# Builds the runtime that starts our AppImages: the one of the AppImage
# project from a fixed commit, with packaging/appimage-runtime/runtime.patch
# and the two files beside it. Needs git and Docker.
#
#   scripts/build-appimage-runtime.sh OUTPUT_DIRECTORY
#
# The commit names the exact sources. They in turn fetch libfuse and
# squashfuse by checksum, and the patch pins the Alpine container by its
# digest. Alpine's own packages are the newest of its 3.21 branch, so their
# versions are written beside the runtime.
set -euo pipefail

project_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
ours="$project_dir/packaging/appimage-runtime"
output="$(mkdir -p "$1" && CDPATH= cd -- "$1" && pwd)"
# Release 20251108.
commit=dd6cebedcbddde9c82f89b011e8e1d40b6e43868

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git init --quiet "$work/source"
cd "$work/source"
git fetch --quiet --depth 1 https://github.com/AppImage/type2-runtime.git "$commit"
git checkout --quiet FETCH_HEAD
patch -p1 --fuzz=0 < "$ours/runtime.patch"
cp "$ours/serve.c" "$ours/serve.h" src/runtime/
# What --appimage-version prints.
printf 'https://github.com/AppImage/type2-runtime/commit/%s+flectar' "${commit:0:7}" > src/runtime/version

ARCH="$(uname -m)" bash scripts/docker/build-with-docker.sh
docker run --rm type2-runtime-build apk list --installed 2>/dev/null \
  | sort > "$output/packages.txt"
cp runtime-* "$output/"
(cd "$output" && sha256sum runtime-*)
