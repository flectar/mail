#!/usr/bin/env bash
# Run codesign or stapler, and run it again when it could not reach Apple's
# servers. Any other failure ends it at once, with the tool's exit status.
#
# Usage: scripts/retry-apple-service.sh COMMAND [ARGUMENT...]
#
# `codesign --timestamp` asks timestamp.apple.com once for each signature, and
# `stapler validate` looks the ticket up at Apple. Neither tries again after a
# dropped connection, and a release job that fails needs a new approval.
# Signing has to use --force, so that it starts the file again.
set -euo pipefail

if (($# == 0)); then
  printf 'Usage: retry-apple-service.sh COMMAND [ARGUMENT...]\n' >&2
  exit 1
fi
output="$(mktemp)"
trap 'rm -f "$output"' EXIT

# The waits of staple() in sign-macos-release.sh, about eight minutes in all.
attempts=6
delay=15
for ((attempt = 1; ; attempt++)); do
  status=0
  "$@" >"$output" 2>&1 || status=$?
  cat "$output" >&2
  if ((status == 0)); then
    exit 0
  fi
  # The first two are codesign's. Error 68 is stapler's when the lookup fails.
  # A missing ticket is 65 and a changed app 66.
  if ((attempt == attempts)) ||
    ! grep -q -e 'The timestamp service is not available' \
      -e 'A timestamp was expected but was not found' \
      -e 'action failed! Error 68' "$output"; then
    exit "$status"
  fi
  printf 'Could not reach Apple. Trying %s again in %s seconds (attempt %s of %s).\n' \
    "$1" "$delay" "$((attempt + 1))" "$attempts" >&2
  sleep "$delay"
  delay=$((delay * 2))
done
