#!/usr/bin/env bash
# Build a tiny stand-in for the app, to try the Developer ID signing on
# without the hours a real build takes. It has a program and a library, like
# the real one, and the ad-hoc signatures and ZIP of package-macos.sh.
#
# Usage: scripts/macos-signing-test-app.sh ZIP
set -euo pipefail

zip="${1:?Usage: macos-signing-test-app.sh ZIP}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# sign-macos-release.sh takes the app by this name.
app="$work/Flectar Mail.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Frameworks"
cat > "$work/library.c" <<'EOF'
const char *library(void) { return "library"; }
EOF
cat > "$work/main.c" <<'EOF'
#include <stdio.h>
const char *library(void);
int main(void) { puts(library()); return 0; }
EOF
clang -dynamiclib -install_name @executable_path/../Frameworks/libtest.dylib \
  -o "$contents/Frameworks/libtest.dylib" "$work/library.c"
clang -o "$contents/MacOS/signing-test" "$work/main.c" "$contents/Frameworks/libtest.dylib"
cat > "$contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>signing-test</string>
  <key>CFBundleIdentifier</key><string>com.flectar.mail.signing-test</string>
  <key>CFBundleName</key><string>Flectar Mail signing test</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
</dict>
</plist>
EOF
codesign --force --sign - "$contents/Frameworks/libtest.dylib"
codesign --force --options runtime --sign - "$app"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
