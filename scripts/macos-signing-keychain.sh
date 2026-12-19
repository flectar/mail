#!/usr/bin/env bash
# Hold a code signing identity in a temporary keychain for one CI job.
#
#   scripts/macos-signing-keychain.sh import KEYCHAIN [--throwaway]
#     Reads the base64 PKCS #12 file from FLECTAR_MACOS_CERTIFICATE_BASE64 and
#     its password from FLECTAR_MACOS_CERTIFICATE_PASSWORD, imports it into a
#     new keychain at KEYCHAIN, and prints "IDENTITY_SHA1 TEAM_ID". The
#     identity must be a Developer ID Application certificate issued by
#     Apple's Developer ID G2 authority. --throwaway accepts any identity (a
#     self-signed one in CI tests) and prints "-" for its Team ID.
#   scripts/macos-signing-keychain.sh delete KEYCHAIN
#     Deletes the keychain, which also takes it off the search list.
#
# Nothing here prints or saves the certificate's private key or password.
set -euo pipefail

command="${1:-}"
keychain="${2:-}"
if [[ -z "$keychain" || ( "$command" != import && "$command" != delete ) ]]; then
  printf 'Usage: %s import|delete KEYCHAIN [--throwaway]\n' "$0" >&2
  exit 2
fi

if [[ "$command" == delete ]]; then
  if [[ -e "$keychain" ]]; then
    security delete-keychain "$keychain"
  fi
  rm -f "$keychain"
  exit 0
fi

throwaway=false
if [[ "${3:-}" == --throwaway ]]; then
  throwaway=true
fi
: "${FLECTAR_MACOS_CERTIFICATE_BASE64:?is not set}"
: "${FLECTAR_MACOS_CERTIFICATE_PASSWORD:?is not set}"
if [[ -e "$keychain" ]]; then
  printf 'The keychain already exists: %s\n' "$keychain" >&2
  exit 1
fi
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
chmod 700 "$work"
certificate="$work/signing.p12"
(umask 077 && printf '%s' "$FLECTAR_MACOS_CERTIFICATE_BASE64" | base64 --decode > "$certificate")

# The keychain's own password is random and is needed only here, to unlock it
# for the rest of the job.
keychain_password="$(openssl rand -hex 32)"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
# Put it first in the search list, so codesign finds the identity and its chain.
existing=()
while IFS= read -r line; do
  line="${line#"${line%%[![:space:]]*}"}"
  line="${line#\"}"
  line="${line%\"}"
  if [[ -n "$line" ]]; then
    existing+=("$line")
  fi
done < <(security list-keychains -d user)
security list-keychains -d user -s "$keychain" ${existing[@]+"${existing[@]}"}

# -x: the key can sign but never leave the keychain, not even through the
# security tool ("private keys are non-extractable after being imported").
security import "$certificate" -k "$keychain" -f pkcs12 -x -P "$FLECTAR_MACOS_CERTIFICATE_PASSWORD" \
  -T /usr/bin/codesign >/dev/null
rm -f "$certificate"
# codesign may use the key without a prompt, which CI could never answer.
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" >/dev/null
if [[ "$throwaway" == false ]]; then
  # The chain codesign embeds in each signature. The p12 that Keychain
  # Access exports usually holds only the certificate and its key.
  security import "$project_dir/platform/macos/developer-id-g2-ca.pem" -k "$keychain" -t cert >/dev/null
fi

# The first list holds every identity, trusted or not; a throwaway
# self-signed one is never trusted, so `-v` would hide it.
identities="$(security find-identity -p codesigning "$keychain" |
  sed -n '1,/identities found/p' | grep -E '^[[:space:]]+[0-9]+\) [0-9A-F]{40} ' || true)"
if [[ "$throwaway" == false ]]; then
  identities="$(grep -F '"Developer ID Application: ' <<<"$identities" || true)"
fi
count="$(grep -c . <<<"$identities" || true)"
if [[ "$count" != 1 ]]; then
  printf 'Expected one %s identity in the certificate, found %s.\n' \
    "$([[ "$throwaway" == true ]] && printf 'code signing' || printf 'Developer ID Application')" "$count" >&2
  exit 1
fi
hash="$(awk '{print $2}' <<<"$identities")"
if [[ "$throwaway" == true ]]; then
  printf '%s -\n' "$hash"
  exit 0
fi

# Read the Team ID from the certificate itself (its OU field), and check that
# Apple's Developer ID authority issued it.
leaf="$work/leaf.pem"
security find-certificate -a -Z -p "$keychain" |
  awk -v hash="$hash" '
    /^SHA-1 hash: / { keep = ($3 == hash) }
    keep && /BEGIN CERTIFICATE/ { printing = 1 }
    printing { print }
    /END CERTIFICATE/ { printing = 0 }
  ' > "$leaf"
issuer="$(openssl x509 -in "$leaf" -noout -issuer -nameopt RFC2253)"
if [[ "$issuer" != *"CN=Developer ID Certification Authority,OU=G2,O=Apple Inc.,C=US"* ]] ||
  ! security verify-cert -c "$leaf" -p codeSign -k "$keychain" >/dev/null; then
  printf 'The certificate was not issued by the Developer ID Certification Authority (G2): %s\n' "$issuer" >&2
  exit 1
fi
openssl x509 -in "$leaf" -noout -checkend 0 >/dev/null || {
  printf 'The Developer ID certificate has expired.\n' >&2
  exit 1
}
subject="$(openssl x509 -in "$leaf" -noout -subject -nameopt RFC2253)"
if [[ ! "$subject" =~ (^|[=,])OU=([A-Z0-9]{10})(,|$) ]]; then
  printf 'The certificate has no Team ID: %s\n' "$subject" >&2
  exit 1
fi
printf '%s %s\n' "$hash" "${BASH_REMATCH[2]}"
