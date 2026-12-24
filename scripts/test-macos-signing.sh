#!/usr/bin/env bash
# Exercise the Developer ID signing path on macOS with a throwaway self-signed
# identity: the temporary keychain, signing nested code first, and the checks.
# Apple's notary service and Gatekeeper reject such an identity, so only they
# are left out; docs/macos-signing.md says how a release runs them.
#
# Usage: scripts/test-macos-signing.sh [ADHOC_ZIP ARCHITECTURE]
#
# Without arguments it signs a small app built here, with a framework, a
# library and a helper, and runs it, and runs sign-macos-release.sh on the
# test app that the check with the real identity uses. With the ZIP from
# package-macos.sh it runs sign-macos-release.sh on the real app instead, and
# then the app itself, unless this is an Intel Mac and the app is for Apple
# silicon.
set -euo pipefail
trap 'printf "macOS signing test failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
scripts="$project_dir/scripts"
work="$(mktemp -d)"
tested=true
keychain="$work/test.keychain-db"
cleanup() {
  bash "$scripts/macos-signing-keychain.sh" delete "$keychain" || true
  rm -rf "$work"
}
trap cleanup EXIT
# macOS's own bash 3.2 goes on after a false [[ ]] in spite of set -e.
expect() { # VALUE EXPECTED
  if [[ "$1" != "$2" ]]; then
    printf 'Expected "%s" at line %s, found "%s".\n' "$2" "${BASH_LINENO[0]}" "$1" >&2
    exit 1
  fi
}

# Make the identity as docs/macos-signing.md tells an owner without a Mac to:
# a key and a certificate signing request from OpenSSL 3, a DER certificate
# (signed here by the key itself, where Apple's portal would sign it), and a
# .p12 with the encryption the doc names.
openssl="${FLECTAR_TEST_OPENSSL:-$(brew --prefix openssl@3 2>/dev/null || true)/bin/openssl}"
if ! "$openssl" version 2>/dev/null | grep -q '^OpenSSL 3\.'; then
  printf 'OpenSSL 3 is needed for this test; set FLECTAR_TEST_OPENSSL.\n' >&2
  exit 1
fi
"$openssl" version
"$openssl" req -new -newkey rsa:2048 -nodes -keyout "$work/identity.key" -out "$work/identity.csr" \
  -subj "/emailAddress=ci@example.com/CN=Flectar Mail CI throwaway identity/C=US" 2>/dev/null
printf '%s\n' 'basicConstraints = critical, CA:false' 'keyUsage = critical, digitalSignature' \
  'extendedKeyUsage = critical, codeSigning' > "$work/extensions.cnf"
"$openssl" x509 -req -in "$work/identity.csr" -signkey "$work/identity.key" -days 1 \
  -extfile "$work/extensions.cnf" -outform DER -out "$work/identity.cer" 2>/dev/null
"$openssl" x509 -inform DER -in "$work/identity.cer" -out "$work/identity.pem"
FLECTAR_MACOS_CERTIFICATE_PASSWORD="$("$openssl" rand -hex 16)"
export FLECTAR_MACOS_CERTIFICATE_PASSWORD
"$openssl" pkcs12 -export -inkey "$work/identity.key" -in "$work/identity.pem" \
  -name "Flectar Mail CI throwaway identity" -out "$work/identity.p12" \
  -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
  -passout env:FLECTAR_MACOS_CERTIFICATE_PASSWORD

# Whether this macOS reads OpenSSL 3's default .p12 encryption (AES-256-CBC
# with PBKDF2 and a SHA-256 MAC). Only reported: the doc doesn't rely on it.
"$openssl" pkcs12 -export -inkey "$work/identity.key" -in "$work/identity.pem" \
  -name "Flectar Mail CI default encryption" -out "$work/default.p12" \
  -passout env:FLECTAR_MACOS_CERTIFICATE_PASSWORD
probe="$work/probe.keychain-db"
security create-keychain -p probe "$probe"
if security import "$work/default.p12" -k "$probe" -f pkcs12 \
  -P "$FLECTAR_MACOS_CERTIFICATE_PASSWORD" > "$work/probe.log" 2>&1; then
  printf 'macOS %s imports a .p12 with OpenSSL 3 default encryption.\n' "$(sw_vers -productVersion)"
else
  printf 'macOS %s refuses a .p12 with OpenSSL 3 default encryption: %s\n' \
    "$(sw_vers -productVersion)" "$(cat "$work/probe.log")"
fi
security delete-keychain "$probe"
rm -f "$work/default.p12"

FLECTAR_MACOS_CERTIFICATE_BASE64="$(base64 < "$work/identity.p12" | tr -d '\n')"
export FLECTAR_MACOS_CERTIFICATE_BASE64
# The same identity with Apple's intermediates in the .p12. They are then in
# the new keychain before the script imports them, as when macOS copies the
# issuer of the certificate from another keychain while it imports a .p12.
intermediates_of() {
  case "$1" in
    developer-id) printf '%s' "$project_dir/platform/macos/developer-id-g2-ca.pem" ;;
    distribution) printf '%s' "$project_dir/platform/ios/apple-wwdr-intermediates.pem" ;;
  esac
}
for kind in developer-id distribution; do
  "$openssl" pkcs12 -export -inkey "$work/identity.key" -in "$work/identity.pem" \
    -certfile "$(intermediates_of "$kind")" -out "$work/$kind.p12" \
    -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
    -passout env:FLECTAR_MACOS_CERTIFICATE_PASSWORD
done
rm -f "$work/identity.key"

# The setup script reads the .p12 as it would on the owner's computer.
python3 - "$scripts/configure-macos-signing.py" "$work/identity.p12" <<'PY'
import importlib.util
import os
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("configure", sys.argv[1])
configure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(configure)
pem = configure.setup.read_pkcs12(Path(sys.argv[2]), os.environ["FLECTAR_MACOS_CERTIFICATE_PASSWORD"], "-nokeys")
assert b"BEGIN CERTIFICATE" in pem
PY

# A release refuses any identity but a Developer ID Application one, and the
# App Store any but an Apple Distribution one. The script checks that after it
# imported Apple's intermediates, so this also runs that import, both when the
# keychain has them already and when it doesn't.
import_for_release() { # KIND P12 KEYCHAIN_SCRIPT
  local password="$FLECTAR_MACOS_CERTIFICATE_PASSWORD" base64
  base64="$(base64 < "$2" | tr -d '\n')"
  if [[ "$1" == distribution ]]; then
    FLECTAR_APP_STORE_CERTIFICATE_BASE64="$base64" FLECTAR_APP_STORE_CERTIFICATE_PASSWORD="$password" \
      bash "$3" import "$keychain" --distribution
  else
    FLECTAR_MACOS_CERTIFICATE_BASE64="$base64" bash "$3" import "$keychain"
  fi
}
for kind in developer-id distribution; do
  name='Developer ID Application'
  if [[ "$kind" == distribution ]]; then name='Apple Distribution'; fi
  for p12 in identity "$kind"; do
    if import_for_release "$kind" "$work/$p12.p12" "$scripts/macos-signing-keychain.sh" > "$work/refused" 2>&1; then
      printf 'The keychain import accepted a self-signed identity for a release.\n' >&2
      exit 1
    fi
    if ! grep -q "^Expected one $name identity in the certificate, found 0" "$work/refused"; then
      printf 'The %s import of %s.p12 failed before the identity check:\n' "$kind" "$p12" >&2
      cat "$work/refused" >&2
      exit 1
    fi
    # All of the intermediates and the identity's own certificate.
    expected=$(($(grep -c 'BEGIN CERTIFICATE' "$(intermediates_of "$kind")") + 1))
    expect "$(security find-certificate -a -Z "$keychain" | grep -c '^SHA-1 hash: ')" "$expected"
    bash "$scripts/macos-signing-keychain.sh" delete "$keychain"
    printf 'The %s intermediates are in the keychain, imported after %s.p12.\n' "$kind" "$p12"
  done
done

# An intermediate that is neither there nor importable stops the script.
mkdir -p "$work/broken/scripts" "$work/broken/platform/macos"
cp "$scripts/macos-signing-keychain.sh" "$work/broken/scripts/"
printf '%s\n' '-----BEGIN CERTIFICATE-----' 'bm90IGEgY2VydGlmaWNhdGU=' '-----END CERTIFICATE-----' \
  > "$work/broken/platform/macos/developer-id-g2-ca.pem"
if import_for_release developer-id "$work/identity.p12" "$work/broken/scripts/macos-signing-keychain.sh" \
  > "$work/refused" 2>&1; then
  printf 'The keychain import accepted a broken intermediate.\n' >&2
  exit 1
fi
grep -q '^Could not import an intermediate certificate from platform/macos/developer-id-g2-ca.pem' "$work/refused"
bash "$scripts/macos-signing-keychain.sh" delete "$keychain"

read -r identity team < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain" --throwaway)
expect "$(grep -cE '^[0-9A-F]{40} -$' <<<"$identity $team")" 1
security list-keychains -d user | grep -qF "$keychain"

# An app with each kind of nested code: a versioned framework, a loose
# library in Frameworks, as PDFium is, and a helper executable.
app="$work/Signing Test.app"
contents="$app/Contents"
framework="$contents/Frameworks/Greeting.framework"
mkdir -p "$contents/MacOS" "$framework/Versions/A/Resources"
cat > "$work/greeting.c" <<'EOF'
const char *greeting(void) { return "framework"; }
EOF
cat > "$work/library.c" <<'EOF'
const char *library(void) { return "library"; }
EOF
cat > "$work/helper.c" <<'EOF'
#include <stdio.h>
int main(void) { puts("helper"); return 0; }
EOF
cat > "$work/main.c" <<'EOF'
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <mach-o/dyld.h>
#include <libgen.h>
const char *greeting(void);
int main(void) {
  char path[4096]; uint32_t size = sizeof path;
  if (_NSGetExecutablePath(path, &size) != 0) return 2;
  char library_path[4096];
  snprintf(library_path, sizeof library_path, "%s/../Frameworks/libtest.dylib", dirname(path));
  /* Loaded at run time, as the PDF worker loads PDFium. */
  void *handle = dlopen(library_path, RTLD_NOW);
  if (!handle) { fprintf(stderr, "%s\n", dlerror()); return 1; }
  const char *(*library)(void) = (const char *(*)(void))dlsym(handle, "library");
  printf("%s %s\n", greeting(), library());
  return 0;
}
EOF
clang -dynamiclib -install_name @rpath/Greeting.framework/Versions/A/Greeting \
  -o "$framework/Versions/A/Greeting" "$work/greeting.c"
ln -s A "$framework/Versions/Current"
ln -s Versions/Current/Greeting "$framework/Greeting"
ln -s Versions/Current/Resources "$framework/Resources"
cat > "$framework/Versions/A/Resources/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>Greeting</string>
  <key>CFBundleIdentifier</key><string>com.flectar.mail.signing-test.greeting</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
</dict>
</plist>
EOF
clang -dynamiclib -install_name @rpath/libtest.dylib -o "$contents/Frameworks/libtest.dylib" "$work/library.c"
clang -o "$contents/MacOS/helper" "$work/helper.c"
clang -o "$contents/MacOS/signing-test" "$work/main.c" \
  -F "$contents/Frameworks" -framework Greeting -Wl,-rpath,@executable_path/../Frameworks
cat > "$contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>signing-test</string>
  <key>CFBundleIdentifier</key><string>com.flectar.mail.signing-test</string>
  <key>CFBundlePackageType</key><string>APPL</string>
</dict>
</plist>
EOF

bash "$scripts/sign-macos-app.sh" "$app" "$identity" | tee "$work/signed"
# Deepest first: the framework's code before the framework, and the three
# items one level down (in any order) after it.
signed_order="$(sed -n 's/^Signing //p' "$work/signed")"
first="$(head -n 1 <<<"$signed_order")"
rest="$(tail -n +2 <<<"$signed_order" | sort)"
if [[ "$first" != "Contents/Frameworks/Greeting.framework/Versions/A/Greeting" ||
  "$rest" != "Contents/Frameworks/Greeting.framework
Contents/Frameworks/libtest.dylib
Contents/MacOS/helper" ]]; then
  printf 'Nested code was not signed deepest first:\n%s\n' "$signed_order" >&2
  exit 1
fi
for path in "$contents/MacOS/signing-test" "$contents/MacOS/helper" \
  "$contents/Frameworks/libtest.dylib" "$framework"; do
  codesign --display --verbose=2 "$path" 2>&1 | grep -q '^Authority=Flectar Mail CI throwaway identity$'
done
# The hardened runtime lets the signed app load its own libraries.
expect "$("$contents/MacOS/signing-test")" "framework library"
expect "$("$contents/MacOS/helper")" helper

# A changed file inside breaks the signature, and the check notices.
printf 'changed' >> "$framework/Versions/A/Resources/Info.plist"
if codesign --verify --deep --strict "$app" 2>/dev/null; then
  printf 'The signature check missed a changed nested file.\n' >&2
  exit 1
fi

bash "$scripts/macos-signing-keychain.sh" delete "$keychain"
if security list-keychains -d user | grep -qF "$keychain" || [[ -e "$keychain" ]]; then
  printf 'The temporary keychain was not removed.\n' >&2
  exit 1
fi

if [[ $# -ge 2 ]]; then
  FLECTAR_MACOS_THROWAWAY_IDENTITY=1 bash "$scripts/sign-macos-release.sh" "$1" "$work/release" "$2"
  expect "$(cat "$work/release/macos-signing.txt")" throwaway
  for download in "$work/release/flectar-mail-macos-$2.zip" "$work/release/flectar-mail-macos-$2.dmg"; do
    test -s "$download"
  done
  codesign --display --verbose=2 "$work/release/flectar-mail-macos-$2.dmg" 2>&1 |
    grep -q '^Authority=Flectar Mail CI throwaway identity$'
  # sign-macos-release.sh never runs the app. Test it as the
  # macos-release-check job does: from the ZIP people download, with no
  # signing identity or secret around.
  unset FLECTAR_MACOS_CERTIFICATE_BASE64 FLECTAR_MACOS_CERTIFICATE_PASSWORD
  mkdir "$work/downloaded"
  ditto -x -k "$work/release/flectar-mail-macos-$2.zip" "$work/downloaded"
  codesign --verify --deep --strict "$work/downloaded/Flectar Mail.app"
  # As in package-macos.sh: `uname -m` can't tell Rosetta from an Intel Mac.
  if [[ "$2" == arm64 && "$(sysctl -n hw.optional.arm64 2>/dev/null)" != 1 ]]; then
    tested=false
  else
    python3 "$scripts/test-pdf-preview.py" "$work/downloaded/Flectar Mail.app/Contents/MacOS/flectar-mail"
    printf 'The PDF preview test passed on the re-signed app from the ZIP.\n'
    if [[ -f "$work/downloaded/Flectar Mail.app/Contents/Frameworks/libflectar-mail-look.dylib" ]]; then
      python3 "$scripts/test-macos-look.py" "$work/downloaded/Flectar Mail.app"
      printf 'Both looks started on the re-signed app from the ZIP.\n'
    fi
  fi
else
  architecture="$(uname -m)"
  bash "$scripts/macos-signing-test-app.sh" "$work/test-app.zip"
  FLECTAR_MACOS_THROWAWAY_IDENTITY=1 bash "$scripts/sign-macos-release.sh" \
    "$work/test-app.zip" "$work/release" "$architecture"
  mkdir "$work/downloaded"
  ditto -x -k "$work/release/flectar-mail-macos-$architecture.zip" "$work/downloaded"
  expect "$("$work/downloaded/Flectar Mail.app/Contents/MacOS/signing-test")" library
fi
printf 'The macOS signing path works with a throwaway identity.\n'
if [[ "$tested" == false ]]; then
  printf 'NOT TESTED: this Mac cannot run the re-signed app.\n'
fi
