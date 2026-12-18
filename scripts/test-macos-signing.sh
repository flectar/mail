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

# macOS's own LibreSSL writes PKCS #12 files that `security import` reads;
# OpenSSL 3's defaults it can't.
openssl=/usr/bin/openssl
cat > "$work/identity.cnf" <<'EOF'
[req]
distinguished_name = name
x509_extensions = extensions
prompt = no
[name]
CN = Flectar Mail CI throwaway identity
OU = CITHROWAWY
[extensions]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF
"$openssl" req -x509 -newkey rsa:2048 -nodes -days 1 -config "$work/identity.cnf" \
  -keyout "$work/identity.key" -out "$work/identity.pem" 2>/dev/null
FLECTAR_MACOS_CERTIFICATE_PASSWORD="$("$openssl" rand -hex 16)"
export FLECTAR_MACOS_CERTIFICATE_PASSWORD
"$openssl" pkcs12 -export -inkey "$work/identity.key" -in "$work/identity.pem" \
  -name "Flectar Mail CI throwaway identity" -out "$work/identity.p12" \
  -passout env:FLECTAR_MACOS_CERTIFICATE_PASSWORD
FLECTAR_MACOS_CERTIFICATE_BASE64="$(base64 < "$work/identity.p12" | tr -d '\n')"
export FLECTAR_MACOS_CERTIFICATE_BASE64
rm -f "$work/identity.key"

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
fi
printf 'The macOS signing path works with a throwaway identity.\n'
