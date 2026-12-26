#!/usr/bin/env python3
"""Check an AppGallery package before it is signed.

Usage: check-app.py PACKAGE.app BUNDLE VERSION_NAME VERSION_CODE LIBRARY...

hvigor packs whatever the project holds without a word about what is missing,
and AppGallery finds out days later or not at all. So this reads the package
back: one release hap for phones, tablets and PCs, with this bundle name and
version, the native libraries and the license notices.
"""

import io
import json
import sys
import zipfile

DEVICES = {"phone", "tablet", "2in1"}


def problems(app, bundle, version_name, version_code, libraries):
    names = app.namelist()
    haps = [name for name in names if name.endswith(".hap")]
    if len(haps) != 1 or "pack.info" not in names:
        yield f"expected one hap and pack.info, found {names}"
        return
    hap = zipfile.ZipFile(io.BytesIO(app.read(haps[0])))
    files = set(hap.namelist())
    manifest = json.loads(hap.read("module.json"))
    module, info = manifest["module"], manifest["app"]
    expected = {
        "bundleName": bundle,
        "versionName": version_name,
        "versionCode": int(version_code),
        "apiReleaseType": "Release",
    }
    for key, value in expected.items():
        if info.get(key) != value:
            yield f"{key} is {info.get(key)!r}, expected {value!r}"
    if info.get("debug"):
        yield "it is a debug build"
    if set(module["deviceTypes"]) != DEVICES:
        yield f"it is for {module['deviceTypes']}, expected {sorted(DEVICES)}"
    wanted = [f"libs/arm64-v8a/{library}" for library in libraries]
    wanted += ["ets/modules.abc", "resources.index", "resources/rawfile/THIRD_PARTY_NOTICES.md"]
    for name in wanted:
        if name not in files:
            yield f"{name} is missing"


def main():
    if len(sys.argv) < 6:
        raise SystemExit(__doc__)
    path, *expected = sys.argv[1:5]
    with zipfile.ZipFile(path) as app:
        found = list(problems(app, *expected, sys.argv[5:]))
    for problem in found:
        print(f"{path}: {problem}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
