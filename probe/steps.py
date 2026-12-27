"""steps.py RECORD-DIR : ends with 1 unless every view was really there while functions were recorded: the app ran, stayed in front, and called functions of its own at each."""
import sys
marks = [l.split() for l in open(f"{sys.argv[1]}/marks")]; at = {m[-1]: int(m[2]) if len(m) == 4 else -1 for m in marks}; wrong = []
# A view opened for the first time, and the step before it. 20 is far below what the smallest one called.
for view, before in (("empty-provider", "empty-back"), ("message-190", "list-top"), ("search", "message-370-scrolled"), ("calendar", "after-search"), ("contacts", "calendar-scrolled"), ("files", "contacts"), ("sidebar", "mail"), ("settings", "sidebar"),
                     ("compose", "list-again"), ("compose-text", "compose"), ("back-again", "background")):
    if min(at.get(view, -1), at.get(before, -1)) < 0 or at[view] - at[before] < (0 if view == "back-again" else 1 if view in ("sidebar", "files") else 20): wrong.append(f"{view}: {at.get(before)} functions before, {at.get(view)} after")
notes = [l.strip() for l in open(f"{sys.argv[1]}/probe.log") if "isn't in front" in l or "STOP" in l]
for l in wrong + notes: print("not recorded as it should be:", l)
sys.exit(bool(wrong or notes))
