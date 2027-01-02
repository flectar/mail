#!/usr/bin/env python3
"""Print what a signed HarmonyOS profile grants, and check test requirements.

Usage:
  profile-info.py PROFILE.p7b [--require-pasteboard] [--require-reminders]

The profile is the signed .p7b file (or the JSON hap-sign-tool verify-profile
writes). This reads the embedded JSON; use `hap-sign-tool verify-profile` first
when the signature itself needs checking.
"""

import json
import sys


def load_profile(path):
    data = open(path, "rb").read()
    start = data.find(b'{"verifiedPassed"')
    if start < 0:
        start = data.find(b'{"')
    if start < 0:
        raise SystemExit(f"{path}: no profile JSON found")
    text = data[start:].decode("utf-8", "replace")
    profile, _ = json.JSONDecoder().raw_decode(text)
    if "verifiedPassed" in profile:
        if profile["verifiedPassed"] is not True:
            raise SystemExit(f"{path}: profile signature did not verify")
        profile = profile["content"]
    return profile


def main(argv):
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        print(__doc__.strip())
        return 0
    path = argv[1]
    require_pasteboard = "--require-pasteboard" in argv[2:]
    require_reminders = "--require-reminders" in argv[2:]
    profile = load_profile(path)
    bundle = (profile.get("bundle-info") or {}).get("bundle-name", "")
    acls = (profile.get("acls") or {}).get("allowed-acls") or []
    caps = profile.get("app-privilege-capabilities") or []
    validity = profile.get("validity") or {}
    print(f"bundle: {bundle}")
    print(f"type: {profile.get('type', '')}")
    print(f"not-after: {validity.get('not-after', 0)}")
    print(f"allowed-acls: {','.join(acls) or '(none)'}")
    print(f"app-privilege-capabilities: {','.join(caps) or '(none)'}")
    status = 0
    if require_pasteboard and "ohos.permission.READ_PASTEBOARD" not in acls:
        print("MISSING: ohos.permission.READ_PASTEBOARD in acls.allowed-acls", file=sys.stderr)
        status = 1
    if require_reminders and "reminder_capability" not in caps:
        print("MISSING: reminder_capability in app-privilege-capabilities", file=sys.stderr)
        status = 1
    return status


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
