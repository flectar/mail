#!/bin/sh
# Install and launch an OpenHarmony HAP on a connected device, then check that
# the app process starts and its manifest exposes the expected abilities.
#
# Usage:
#   HDC_TARGET=<target> sh platform/ohos/scripts/device-smoke.sh [HAP]
#
# Without HAP the installed package is only checked. The default package is
# com.flectar.mail; override with BUNDLE. This is the device smoke used beside
# the manual checklist in TESTING.md; it does not drive UI flows.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
# env.sh appends to LD_LIBRARY_PATH, so give it a value under `set -u`.
LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}"
# shellcheck disable=SC1091
. "$HERE/env.sh"

BUNDLE="${BUNDLE:-com.flectar.mail}"
TARGET="${HDC_TARGET:-}"
HAP="${1:-}"
HDC="${HDC:-hdc}"

say() { printf '[device-smoke] %s\n' "$*"; }
die() { printf '[device-smoke] ERROR: %s\n' "$*" >&2; exit 1; }

[ -n "$TARGET" ] || die "set HDC_TARGET or configure scripts/env.sh"
command -v "$HDC" >/dev/null 2>&1 || die "hdc not found"
TARGETS="$("$HDC" list targets 2>/dev/null || true)"
printf '%s\n' "$TARGETS" | grep -q "$TARGET" || die "device target $TARGET is not connected"

API="$("$HDC" -t "$TARGET" shell "param get const.ohos.apiversion" 2>/dev/null | tr -d '\r\n')"
say "target=$TARGET API=${API:-unknown} bundle=$BUNDLE"

if [ -n "$HAP" ]; then
    [ -f "$HAP" ] || die "HAP not found: $HAP"
    "$HDC" -t "$TARGET" file send "$HAP" /data/local/tmp/flectar-smoke.hap >/dev/null
    "$HDC" -t "$TARGET" shell "bm install -r -p /data/local/tmp/flectar-smoke.hap; rc=\$?; rm -f /data/local/tmp/flectar-smoke.hap; exit \$rc"
    say "installed $HAP"
fi

INFO="$("$HDC" -t "$TARGET" shell "bm dump -n $BUNDLE" 2>/dev/null || true)"
printf '%s\n' "$INFO" | grep -q "bundleName\": \"$BUNDLE\"" || die "package $BUNDLE is not installed"
for ability in EntryAbility WorkSchedulerAbility; do
    printf '%s\n' "$INFO" | grep -q "\"name\": \"$ability\"" \
        || die "package $BUNDLE does not list $ability"
done
say "abilities present: EntryAbility, WorkSchedulerAbility"

"$HDC" -t "$TARGET" shell "aa start -a EntryAbility -b $BUNDLE >/dev/null 2>&1"
sleep 2
PID="$("$HDC" -t "$TARGET" shell "pidof $BUNDLE" 2>/dev/null | tr -d '\r\n')"
[ -n "$PID" ] || die "app process did not start for $BUNDLE"
say "launched $BUNDLE (pid=$PID)"
say "smoke passed"
