#!/usr/bin/env bash
# Exercise the Developer ID signing path on macOS with a throwaway self-signed
# identity: the temporary keychain, signing nested code first, and the checks.
# Apple's notary service and Gatekeeper reject such an identity, so only they
# are left out; docs/macos-signing.md says how a release runs them.
#
# Usage: scripts/test-macos-signing.sh [ADHOC_ZIP ARCHITECTURE]
#
# Without arguments it signs a small app built here, with a framework, a
# library and a helper, and runs it. With the ZIP from package-macos.sh it
# also runs sign-macos-release.sh on the real app.
set -euo pipefail
trap 'printf "macOS signing test failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
scripts="$project_dir/scripts"
work="$(mktemp -d)"
keychain="$work/test.keychain-db"
cleanup() {
  bash "$scripts/macos-signing-keychain.sh" delete "$keychain" || true
  rm -rf "$work"
}
trap cleanup EXIT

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

# A release refuses any identity but a Developer ID Application one.
if bash "$scripts/macos-signing-keychain.sh" import "$keychain" > "$work/refused" 2>&1; then
  printf 'The keychain import accepted a self-signed identity for a release.\n' >&2
  exit 1
fi
grep -q 'Developer ID Application' "$work/refused"
bash "$scripts/macos-signing-keychain.sh" delete "$keychain"

read -r identity team < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain" --throwaway)
[[ "$identity" =~ ^[0-9A-F]{40}$ && "$team" == - ]]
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
[[ "$("$contents/MacOS/signing-test")" == "framework library" ]]
[[ "$("$contents/MacOS/helper")" == helper ]]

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
  [[ "$(cat "$work/release/macos-signing.txt")" == throwaway ]]
  for download in "$work/release/flectar-mail-macos-$2.zip" "$work/release/flectar-mail-macos-$2.dmg"; do
    [[ -s "$download" ]]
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
  python3 "$scripts/test-pdf-preview.py" "$work/downloaded/Flectar Mail.app/Contents/MacOS/flectar-mail"
  printf 'The PDF preview test passed on the re-signed app from the ZIP.\n'
  if [[ -f "$work/downloaded/Flectar Mail.app/Contents/Frameworks/libflectar-mail-look.dylib" ]]; then
    python3 "$scripts/test-macos-look.py" "$work/downloaded/Flectar Mail.app"
    printf 'Both looks started on the re-signed app from the ZIP.\n'
  fi
fi
printf 'The macOS signing path works with a throwaway identity.\n'
