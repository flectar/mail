#!/bin/bash
# What AppKit asks before it calls the system's own language one that reads from right to left.
sw_vers | tr '\n' ' '; uname -m
printf 'import AppKit\nlet app = NSApplication.shared\nprint(app.userInterfaceLayoutDirection.rawValue)\n' > a.swift
swiftc -swift-version 5 -suppress-warnings a.swift -o a || exit 1
show() { # NAME...: their code, one line each for what they call and the names they use
  { echo 'breakpoint set -n main'; echo run; for n in "$@"; do echo "disassemble -n \"$n\""; done; echo quit; } > cmds
  lldb -b -s cmds ./a 2>&1 | cut -c1-190
}
seen=" "
next=(NSUseRTLForSystemUI NSWindowShouldFlipTitleControlsForRTLDefaultValueFunction)
for level in 1 2 3; do
  echo "=== level $level: ${next[*]}"
  show "${next[@]}" > code.txt
  if [ $level = 1 ]; then grep -E "^ +0x|^[A-Za-z]+\`" code.txt | head -260; else grep -E "^[A-Za-z]+\`|; @\"|; \"|symbol stub|callq|	bl |; <?[A-Za-z_]" code.txt | head -260; fi
  for n in "${next[@]}"; do seen="$seen$n "; done
  next=()
  while read -r n; do case "$seen" in *" $n "*) ;; *) next+=("$n") ;; esac; done < <(grep -oE '; (_?(NS|CF|_NS|_CF|_LS|CT|IS)[A-Za-z0-9_]*(RTL|irection|anguage|ocaliz|ystemUI|haracter)[A-Za-z0-9_]*|[+-]\[NS[^]]*(RTL|irection|anguage|ocaliz)[^]]*\])$|symbol stub for: [^ ]*(RTL|irection|anguage|ocaliz)[^ ]*' code.txt | sed -E 's/^; //; s/symbol stub for: //' | sort -u | head -8)
  [ ${#next[@]} = 0 ] && break
done
