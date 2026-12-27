#!/bin/bash
# What decides the side of a window's buttons, and what puts them on the right on a Mac in English.
sw_vers | tr '\n' ' '; uname -m
swiftc -swift-version 5 -suppress-warnings .probe/titlebar.swift -o probe || exit 1
bundle() { # NAME LANGUAGE...
  local n=$1; shift; mkdir -p "$n.app/Contents/MacOS"; cp probe "$n.app/Contents/MacOS/probe"
  { echo '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleDevelopmentRegion</key><string>en</string><key>CFBundleExecutable</key><string>probe</string>'
    echo "<key>CFBundleIdentifier</key><string>test.probe.$n</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleName</key><string>$n</string>"
    if [ $# -gt 0 ]; then echo '<key>CFBundleLocalizations</key><array>'; printf '<string>%s</string>' "$@"; echo '</array>'; fi
    echo '</dict></plist>'; } > "$n.app/Contents/Info.plist"
}
bundle without en fr; bundle with en fr ar
try() { printf '%-52s ' "$1"; shift; "$@" 2>/dev/null || echo "failed: $?"; }
A=./without.app/Contents/MacOS/probe; B=./with.app/Contents/MacOS/probe
try "as it is" $A
try "both switches of Xcode's right-to-left language" $A -AppleTextDirection YES -NSForceRightToLeftWritingDirection YES
try "only the writing direction" $A -NSForceRightToLeftWritingDirection YES
try "only the text direction" $A -AppleTextDirection YES
try "both, and told Arabic" $A -AppleTextDirection YES -NSForceRightToLeftWritingDirection YES -AppleLanguages '(ar)'
try "both, lists Arabic, told Arabic" $B -AppleTextDirection YES -NSForceRightToLeftWritingDirection YES -AppleLanguages '(ar)'
defaults write -g AppleTextDirection -bool YES; defaults write -g NSForceRightToLeftWritingDirection -bool YES; killall cfprefsd; sleep 2
try "both for every app" $A
defaults delete -g AppleTextDirection; defaults delete -g NSForceRightToLeftWritingDirection; killall cfprefsd; sleep 1
echo "=== what AppKit does, from its own code"
cat > cmds <<'E'
breakpoint set -n main
run
image lookup -r -s "(itlebarLayoutDirection|ystemLanguageIs|ystemLayoutDirection|ystemUserInterfaceLayout|RightToLeftSystem|IsRTL)" AppKit
disassemble -n "-[NSWindow windowTitlebarLayoutDirection]"
quit
E
lldb -b -s cmds $A > lldb.txt 2>&1; wc -l lldb.txt; cut -c1-170 lldb.txt | sed -n 1,150p
# One level further: every function of AppKit's own that it calls.
names=$(grep -oE 'symbol stub for: [^ ]+|; ([+-]\[[^]]+\]|_?[A-Za-z_]+[A-Za-z0-9_]*)$' lldb.txt | sed -E 's/symbol stub for: //; s/^; //' | sort -u | grep -vE '^(objc_|main|_objc)' | head -8)
echo "calls: $names"
{ echo 'breakpoint set -n main'; echo run; echo "$names" | while read -r n; do [ -n "$n" ] && echo "disassemble -n \"$n\""; done; echo quit; } > cmds2
lldb -b -s cmds2 $A > lldb2.txt 2>&1; cut -c1-170 lldb2.txt | sed -n 1,220p
