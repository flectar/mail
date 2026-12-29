#!/usr/bin/env python3
"""Self-test for profile-info.py (requirements checks without a signing key)."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "profile-info.py"


def run(path, *args):
    return subprocess.run([sys.executable, str(SCRIPT), str(path), *args],
                          capture_output=True, text=True)


def main():
    profile = {
        "bundle-info": {"bundle-name": "com.example.mail"},
        "type": "debug",
        "validity": {"not-after": 4102444800},
        "acls": {"allowed-acls": ["ohos.permission.READ_PASTEBOARD"]},
        "app-privilege-capabilities": ["reminder_capability"],
    }
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "profile.p7b"
        raw = b"\x30\x82binary-prefix" + json.dumps(profile).encode()
        path.write_bytes(raw)
        ok = run(path, "--require-pasteboard", "--require-reminders")
        assert ok.returncode == 0, (ok.stdout, ok.stderr)
        assert "com.example.mail" in ok.stdout
        assert "READ_PASTEBOARD" in ok.stdout
        assert "reminder_capability" in ok.stdout

        profile["acls"]["allowed-acls"] = []
        profile["app-privilege-capabilities"] = []
        path.write_bytes(b"\x00" + json.dumps(profile).encode())
        missing = run(path, "--require-pasteboard", "--require-reminders")
        assert missing.returncode == 1
        assert "MISSING: ohos.permission.READ_PASTEBOARD" in missing.stderr
        assert "MISSING: reminder_capability" in missing.stderr
    print("profile-info self-test passed")


if __name__ == "__main__":
    main()
