"""failed.py LOG: the tests that failed there as a filter for nextest."""
import re
import sys
text = re.sub(r'\x1b\[[0-9;]*m', '', open(sys.argv[1], errors='replace').read())
found = re.findall(r'^\s+(?:FAIL|TIMEOUT|SIG\w+) \[\s*[\d.]+s\] \(\s*\d+/\d+\) (\S+) (\S+)$', text, re.M)
print(' | '.join(f'(binary_id(={crate}) & test(={name}))' for crate, name in dict.fromkeys(found) if 'text_fit' not in crate))
