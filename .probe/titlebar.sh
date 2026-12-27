#!/bin/bash
# The same program in bundles that list different languages, on a Mac in English and in Arabic.
sw_vers | tr '\n' ' '; echo
swiftc -swift-version 5 -suppress-warnings .probe/titlebar.swift -o probe || exit 1
bundle() { # NAME LANGUAGE...
  local n=$1; shift; mkdir -p "$n.app/Contents/MacOS"; cp probe "$n.app/Contents/MacOS/probe"
  { echo '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleDevelopmentRegion</key><string>en</string><key>CFBundleExecutable</key><string>probe</string>'
    echo "<key>CFBundleIdentifier</key><string>test.probe.$n</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleName</key><string>$n</string>"
    if [ $# -gt 0 ]; then echo '<key>CFBundleLocalizations</key><array>'; printf '<string>%s</string>' "$@"; echo '</array>'; fi
    echo '</dict></plist>'; } > "$n.app/Contents/Info.plist"
}
bundle without en fr; bundle with en fr ar; bundle silent
try() { printf '%-44s ' "$1"; shift; "$@" 2>/dev/null || echo "failed: $?"; }
all() { # WHAT
  try "$1, lists no Arabic" ./without.app/Contents/MacOS/probe
  try "$1, lists Arabic" ./with.app/Contents/MacOS/probe
  try "$1, lists nothing" ./silent.app/Contents/MacOS/probe
  try "$1, no bundle" ./probe
}
all "Mac in English"
try "told Arabic, lists no Arabic" ./without.app/Contents/MacOS/probe -AppleLanguages '(ar)'
try "told Arabic, lists Arabic" ./with.app/Contents/MacOS/probe -AppleLanguages '(ar)'
defaults write -g AppleLanguages -array ar en; killall cfprefsd; sleep 2
all "Mac in Arabic"
try "Mac in Arabic, app told English" ./with.app/Contents/MacOS/probe -AppleLanguages '(en)'
defaults write -g AppleLanguages -array he en; killall cfprefsd; sleep 2
try "Mac in Hebrew, lists only Arabic" ./with.app/Contents/MacOS/probe
defaults write -g AppleLanguages -array en ar; killall cfprefsd; sleep 2
try "Mac in English then Arabic, lists Arabic" ./with.app/Contents/MacOS/probe
echo "-- the whole computer in Arabic, as Setup Assistant and System Settings leave it"
defaults write -g AppleLanguages -array ar en; defaults write -g AppleLocale ar_SA
sudo defaults write /Library/Preferences/.GlobalPreferences AppleLanguages -array ar en; sudo defaults write /Library/Preferences/.GlobalPreferences AppleLocale ar_SA
sudo killall cfprefsd; killall cfprefsd; sleep 2
all "computer in Arabic"
sudo languagesetup -langspec ar 2>&1 | tail -2; sudo killall cfprefsd; sleep 2
all "after languagesetup"
echo "-- a new login would read these:"; defaults read -g AppleLanguages | tr '\n' ' '; sudo defaults read /Library/Preferences/.GlobalPreferences AppleLanguages | tr '\n' ' '; echo
echo "-- what AppKit asks for the title bar"
cat > cmds <<'X'
breakpoint set -n main
run
disassemble -n "-[NSWindow windowTitlebarLayoutDirection]"
disassemble -n "-[NSApplication userInterfaceLayoutDirection]"
quit
X
lldb -b -s cmds ./without.app/Contents/MacOS/probe 2>&1 | grep -E "symbol stub|objc_msgSend|bl |call|;|->|<\+0>|AppKit" | head -70
