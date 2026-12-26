#!/usr/bin/env bash
# Sign the macOS app with the Developer ID, notarize it, staple the tickets,
# and rebuild the ZIP and disk image from it.
#
# Usage: scripts/sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE
#
# ADHOC_ZIP is the ZIP that package-macos.sh built. OUTPUT_DIR receives
# flectar-mail-macos-ARCHITECTURE.zip and .dmg, and macos-signing.txt, which
# names the signing for the release notes.
#
# Environment, from the macos-release environment (docs/macos-signing.md):
#   FLECTAR_MACOS_CERTIFICATE_BASE64    the Developer ID Application .p12
#   FLECTAR_MACOS_CERTIFICATE_PASSWORD  its password
#   FLECTAR_MACOS_TEAM_ID               the Team ID the certificate must carry
#   FLECTAR_MACOS_NOTARY_KEY_ID         App Store Connect team API key ID
#   FLECTAR_MACOS_NOTARY_ISSUER_ID      its issuer ID
#   FLECTAR_MACOS_NOTARY_KEY_BASE64     its .p8 private key
#
# With FLECTAR_MACOS_THROWAWAY_IDENTITY=1 the certificate may be any identity,
# such as a self-signed one in CI tests. Apple's notary service and Gatekeeper
# reject those, so notarization, stapling and the Gatekeeper checks are
# skipped, and nothing else is.
#
# The script never runs the app it signs.
set -euo pipefail
trap 'printf "macOS signing failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

adhoc_zip="${1:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
output_dir="${2:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
architecture="${3:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
scripts="$project_dir/scripts"
throwaway="${FLECTAR_MACOS_THROWAWAY_IDENTITY:-}"

if [[ "$throwaway" != 1 ]]; then
  for name in FLECTAR_MACOS_TEAM_ID FLECTAR_MACOS_NOTARY_KEY_ID \
    FLECTAR_MACOS_NOTARY_ISSUER_ID FLECTAR_MACOS_NOTARY_KEY_BASE64; do
    if [[ -z "${!name:-}" ]]; then
      printf '%s is not set.\n' "$name" >&2
      exit 1
    fi
  done
fi

work="$(mktemp -d)"
chmod 700 "$work"
keychain="$work/signing.keychain-db"
cleanup() {
  bash "$scripts/macos-signing-keychain.sh" delete "$keychain" || true
  rm -rf "$work"
}
trap cleanup EXIT

if [[ "$throwaway" == 1 ]]; then
  read -r identity team_id < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain" --throwaway)
  team_id=""
else
  read -r identity team_id < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain")
  if [[ "$team_id" != "$FLECTAR_MACOS_TEAM_ID" ]]; then
    printf 'The certificate belongs to team %s, not %s.\n' "$team_id" "$FLECTAR_MACOS_TEAM_ID" >&2
    exit 1
  fi
fi
if [[ -z "${identity:-}" ]]; then
  printf 'No signing identity was imported.\n' >&2
  exit 1
fi

mkdir "$work/unpacked"
# The ZIP comes from a job that compiled every dependency, and it is unpacked
# here next to this job's keys and scripts. The app holds only files and
# folders, so refuse links and paths out of the folder before ditto runs.
python3 -I "$scripts/check-macos-app-zip.py" "$adhoc_zip"
ditto -x -k "$adhoc_zip" "$work/unpacked"
app="$work/unpacked/Flectar Mail.app"
bash "$scripts/sign-macos-app.sh" "$app" "$identity" "$team_id"
# Nothing here runs the app: it comes from a job that compiled every
# dependency, and this job holds the signing secrets. The macos-release-check
# job runs the PDF test on the signed app, without any secret.

notary_key="$work/notary-key.p8"
# Two uploads and two waits have to fit into timeout-minutes of the jobs in
# native-platforms.yml and macos-signing.yml, with 25 minutes for the rest.
notary_minutes=60
upload_minutes=15
upload_try_seconds=300
# LIMIT ends notarytool after that many seconds, 0 never. macOS has no
# timeout(1), but an alarm set by its perl stays with the command it starts.
notarytool() { # LIMIT ACTION SUBJECT [OPTION...]
  local limit="$1" action="$2" subject="$3"
  shift 3
  perl -e 'alarm shift; exec @ARGV or die "$ARGV[0]: $!\n"' "$limit" \
    xcrun notarytool "$action" "$subject" --key "$notary_key" --key-id "$FLECTAR_MACOS_NOTARY_KEY_ID" \
    --issuer "$FLECTAR_MACOS_NOTARY_ISSUER_ID" "$@"
}

# The value of a field in the JSON that notarytool printed, or "-".
notary_field() {
  python3 -c 'import json, sys
try:
    print(json.load(sys.stdin).get(sys.argv[1]) or "-")
except ValueError:
    print("-")' "$1" <<<"$2"
}

# Whether another try can't help: Apple refused the request with a 4xx answer
# (but 408 and 429 ask for patience), or notarytool refused the file, the key
# or an option before it asked Apple (exit 64, or "invalidP8").
notary_refused() { # EXIT_STATUS ERROR_FILE
  local answer
  if (($1 == 64)) || grep -q 'Error: invalidP8' "$2"; then
    return 0
  fi
  answer="$(grep -ioE 'status ?code: (Optional\()?4[0-9][0-9]' "$2" || true)"
  [[ -n "$answer" && "$answer" != *408 && "$answer" != *429 ]]
}

notarize() {
  local file="$1" name result submission status deadline left limit code attempt delay=15
  name="$(basename "$file")"
  # Submit and wait in two steps, so the ID is known when the waiting fails.
  # notarytool prints the ID once the upload is complete. Until then nothing
  # is notarized, and Apple says to start the upload again, under a new ID.
  # An upload that stalls ends by itself after about 200 seconds. The limit is
  # for one that crawls, since an upload usually takes less than a minute.
  deadline=$((SECONDS + upload_minutes * 60))
  for ((attempt = 1; ; attempt++)); do
    printf 'Submitting %s to the notary service.\n' "$name"
    left=$((deadline - SECONDS))
    limit=$((left < upload_try_seconds ? left : upload_try_seconds))
    code=0
    result="$(notarytool "$limit" submit "$file" --output-format json 2>"$work/notary-error")" || code=$?
    cat "$work/notary-error" >&2
    submission="$(notary_field id "$result")"
    if ((code == 0)) && [[ "$submission" != - ]]; then
      break
    fi
    if ((attempt == 6 || SECONDS + delay + 30 >= deadline)) || notary_refused "$code" "$work/notary-error"; then
      printf 'Could not submit %s to the notary service (exit %s):\n%s\n' "$name" "$code" "$result" >&2
      exit 1
    fi
    printf 'The upload of %s failed (exit %s). Trying again in %s seconds (attempt %s of 6).\n' \
      "$name" "$code" "$delay" "$((attempt + 1))" >&2
    sleep "$delay"
    delay=$((delay * 2))
  done
  printf 'Submission %s was uploaded.\n' "$submission"
  deadline=$((SECONDS + notary_minutes * 60))
  for ((attempt = 1; ; attempt++)); do
    left=$((deadline - SECONDS))
    code=0
    # The exit status doesn't tell an Invalid submission from an accepted
    # one, so the status in the output decides.
    result="$(notarytool 0 wait "$submission" --timeout "${left}s" --output-format json)" || code=$?
    status="$(notary_field status "$result")"
    case "$status" in
      Accepted | Invalid | Rejected) break ;;
    esac
    # 124 is how notarytool ends at its own time limit.
    if [[ "$status" == "In Progress" ]] || ((code == 124 || SECONDS + 30 >= deadline)); then
      printf 'Apple has not finished with submission %s (%s) after %s minutes.\n' \
        "$submission" "$name" "$notary_minutes" >&2
      printf '%s\n' 'The signing itself worked. Apple can hold the first submissions of a new team or app for a day or two.' \
        'Wait a day before you start this again (docs/macos-signing.md).' >&2
      exit 1
    fi
    if ((attempt == 10)); then
      printf 'Lost the connection to the notary service %s times. Apple goes on with submission %s (%s).\n' \
        "$attempt" "$submission" "$name" >&2
      exit 1
    fi
    printf 'Waiting for submission %s failed (exit %s). Waiting for it again in 30 seconds (attempt %s of 10).\n%s\n' \
      "$submission" "$code" "$((attempt + 1))" "$result" >&2
    sleep 30
  done
  printf 'Submission %s: %s\n' "$submission" "$status"
  # Apple advises reading the log even after a success, for warnings.
  if notarytool 0 log "$submission" "$work/notary-log.json" >/dev/null; then
    python3 -m json.tool "$work/notary-log.json"
  else
    printf 'Could not fetch the notary log for %s.\n' "$submission" >&2
  fi
  if [[ "$status" != Accepted ]]; then
    printf 'Notarization of %s failed:\n%s\n' "$name" "$result" >&2
    exit 1
  fi
}

# Apple can publish the ticket a little after it accepts a submission, and
# stapler fails until then. Try again with the waits of Node.js
# (nodejs/node#66855), and never submit again for it.
staple() {
  local attempt code delay=15
  for ((attempt = 1; ; attempt++)); do
    code=0
    xcrun stapler staple "$1" || code=$?
    if ((code == 0)); then
      return 0
    fi
    if ((attempt == 6)); then
      printf 'Apple accepted %s, but its ticket could not be stapled.\n' "$(basename "$1")" >&2
      return "$code"
    fi
    printf 'Could not staple %s (exit %s). Trying again in %s seconds (attempt %s of 6).\n' \
      "$(basename "$1")" "$code" "$delay" "$((attempt + 1))" >&2
    sleep "$delay"
    delay=$((delay * 2))
  done
}

if [[ "$throwaway" != 1 ]]; then
  (umask 077 && printf '%s' "$FLECTAR_MACOS_NOTARY_KEY_BASE64" | base64 --decode > "$notary_key")
  # A ZIP can't hold a stapled ticket, so notarize the app in a ZIP of its
  # own, staple the app, and only then build the downloads from it.
  ditto -c -k --keepParent "$app" "$work/notarize.zip"
  notarize "$work/notarize.zip"
  staple "$app"
  bash "$scripts/retry-apple-service.sh" xcrun stapler validate "$app"
fi

mkdir -p "$output_dir"
archive="$output_dir/flectar-mail-macos-$architecture"
rm -f "$archive.zip" "$archive.dmg"
ditto -c -k --sequesterRsrc --keepParent "$app" "$archive.zip"
bash "$scripts/macos-disk-image.sh" "$app" "$archive.dmg"
bash "$scripts/retry-apple-service.sh" codesign --force --sign "$identity" --timestamp "$archive.dmg"
codesign --verify --strict --verbose=2 "$archive.dmg"

if [[ "$throwaway" != 1 ]]; then
  notarize "$archive.dmg"
  staple "$archive.dmg"

  # Check the downloads as people get them: the app from the ZIP and the
  # disk image itself.
  mkdir "$work/check"
  ditto -x -k "$archive.zip" "$work/check"
  checked="$work/check/Flectar Mail.app"
  codesign --verify --deep --strict --verbose=2 "$checked"
  bash "$scripts/retry-apple-service.sh" xcrun stapler validate "$checked"
  bash "$scripts/retry-apple-service.sh" xcrun stapler validate "$archive.dmg"
  # spctl fails when it refuses, so keep its reason for the check below.
  app_assessment="$(spctl --assess --type execute --verbose=4 "$checked" 2>&1)" || true
  dmg_assessment="$(spctl --assess --type open --context context:primary-signature --verbose=4 "$archive.dmg" 2>&1)" || true
  printf '%s\n%s\n' "$app_assessment" "$dmg_assessment"
  for assessment in "$app_assessment" "$dmg_assessment"; do
    if [[ "$assessment" != *"accepted"* || "$assessment" != *"source=Notarized Developer ID"* ]]; then
      printf 'Gatekeeper does not accept the download as notarized.\n' >&2
      exit 1
    fi
  done
  printf 'developer-id\n' > "$output_dir/macos-signing.txt"
else
  printf 'throwaway\n' > "$output_dir/macos-signing.txt"
fi
printf 'Built %s.zip and %s.dmg\n' "$archive" "$archive"
