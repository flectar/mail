#!/usr/bin/env bash
# Sign an app bundle with a signing identity from the keychain, nested code
# first, and check the result.
#
# Usage: scripts/sign-macos-app.sh APP IDENTITY [TEAM_ID]
#
# IDENTITY is the SHA-1 hash or name of a code signing identity. With TEAM_ID,
# every signature must carry that Team ID, and the app is signed without the
# entitlement that turns off library validation: the hardened runtime then
# loads only libraries signed by Apple or by the app's own team, and all of
# ours are. Without TEAM_ID (a throwaway identity in CI) the app keeps the
# entitlement, as the ad-hoc build in package-macos.sh does, because a
# signature without a Team ID never passes library validation.
#
# Apple advises against `codesign --deep` for signing, so every nested code
# item is signed on its own, deepest first, before the bundle that holds it.
set -euo pipefail

app="${1:?Usage: sign-macos-app.sh APP IDENTITY [TEAM_ID]}"
identity="${2:?Usage: sign-macos-app.sh APP IDENTITY [TEAM_ID]}"
team_id="${3:-}"
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
entitlements="$project_dir/platform/macos/flectar-mail.entitlements"

if [[ ! -d "$app/Contents/MacOS" ]]; then
  printf 'Not an app bundle: %s\n' "$app" >&2
  exit 1
fi
main_executable="$app/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"

# Every option Apple's notary service requires: the hardened runtime and a
# secure timestamp from Apple's timestamp server.
sign=(bash "$project_dir/scripts/retry-apple-service.sh"
  codesign --force --options runtime --timestamp --sign "$identity")

is_macho() {
  [[ -f "$1" && ! -L "$1" ]] && file -b "$1" | grep -q '^Mach-O'
}

# Nested bundles that hold code, and loose Mach-O files (dylibs, helper
# executables) outside them, deepest first. The main executable is signed
# with the app itself. This runs with macOS's own bash 3.2 and BSD tools.
nested=()
listing=""
while IFS= read -r -d '' path; do
  if [[ "$path" == *$'\n'* ]]; then
    printf 'A file name in the app contains a line break: %q\n' "$path" >&2
    exit 1
  fi
  if [[ -d "$path" ]] || { [[ "$path" != "$main_executable" ]] && is_macho "$path"; }; then
    depth="${path//[^\/]/}"
    listing+="${#depth}"$'\t'"$path"$'\n'
  fi
done < <(
  find "$app/Contents" -mindepth 1 \
    \( -type d \( -name '*.framework' -o -name '*.app' -o -name '*.appex' \
       -o -name '*.xpc' -o -name '*.bundle' -o -name '*.plugin' \) -print0 \) \
    -o \( -type f -print0 \)
)
while IFS= read -r path; do
  if [[ -n "$path" ]]; then
    nested+=("$path")
  fi
done < <(printf '%s' "$listing" | sort -t $'\t' -k1,1nr | cut -f2-)

for path in ${nested[@]+"${nested[@]}"}; do
  printf 'Signing %s\n' "${path#"$app"/}"
  "${sign[@]}" "$path"
done

if [[ -n "$team_id" ]]; then
  "${sign[@]}" "$app"
else
  plutil -lint "$entitlements"
  "${sign[@]}" --entitlements "$entitlements" "$app"
fi

# --deep is right for checking: it verifies every nested signature too.
codesign --verify --deep --strict --verbose=2 "$app"

has_line() {
  grep -qxF -- "$2" <<<"$1"
}

for path in "$app" ${nested[@]+"${nested[@]}"}; do
  details="$(codesign --display --verbose=2 "$path" 2>&1)"
  name="${path#"$app"/}"
  if has_line "$details" "Signature=adhoc"; then
    printf '%s still has an ad-hoc signature.\n' "$name" >&2
    exit 1
  fi
  if ! grep -q '^Timestamp=' <<<"$details"; then
    printf '%s has no secure timestamp:\n%s\n' "$name" "$details" >&2
    exit 1
  fi
  if [[ -n "$team_id" ]] && ! has_line "$details" "TeamIdentifier=$team_id"; then
    printf '%s is not signed by team %s:\n%s\n' "$name" "$team_id" "$details" >&2
    exit 1
  fi
done

# Apple's notary service wants the hardened runtime on every executable.
runtime_flag='flags=0x[0-9a-f]+\([a-z,-]*runtime'
for path in "$main_executable" ${nested[@]+"${nested[@]}"}; do
  if [[ "$path" != "$main_executable" ]] && ! { [[ -f "$path" ]] && file -b "$path" | grep -q 'executable'; }; then
    continue
  fi
  details="$(codesign --display --verbose=2 "$path" 2>&1)"
  if [[ ! "$details" =~ $runtime_flag ]]; then
    printf '%s is not signed with the hardened runtime:\n%s\n' "${path#"$app"/}" "$details" >&2
    exit 1
  fi
done

app_entitlements="$(codesign --display --entitlements - --xml "$app" 2>/dev/null || true)"
if [[ -n "$team_id" && "$app_entitlements" == *disable-library-validation* ]]; then
  printf 'The Developer ID app must keep library validation on.\n' >&2
  exit 1
fi
if [[ "$app_entitlements" == *get-task-allow* ]]; then
  printf 'The notary service rejects the get-task-allow entitlement.\n' >&2
  exit 1
fi
printf 'Signed %s and %s nested code items.\n' "$app" "${#nested[@]}"
