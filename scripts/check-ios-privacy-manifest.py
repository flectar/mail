#!/usr/bin/env python3
"""Check that a built iOS app declares every required reason API it uses.

App Store Connect refuses a build whose code uses an API from one of Apple's
required reason categories unless a privacy manifest names the category with
an approved reason. This reads the binaries of the app and of each framework
or extension it embeds, finds those APIs, and checks that the bundle's own
PrivacyInfo.xcprivacy declares each category. The categories, their APIs and
their reasons follow Apple's list:
https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api
"""

import argparse
import os
import plistlib
import subprocess
import sys
from pathlib import Path

MANIFEST = "PrivacyInfo.xcprivacy"

# For each category: the C functions and Foundation constants a binary imports,
# the Objective-C methods and classes it names, and the approved reasons.
CATEGORIES = {
    "NSPrivacyAccessedAPICategoryFileTimestamp": {
        "symbols": {
            "getattrlist", "getattrlistbulk", "fgetattrlist", "getattrlistat",
            "stat", "fstat", "fstatat", "lstat",
            "NSFileCreationDate", "NSFileModificationDate",
            "NSURLContentModificationDateKey", "NSURLCreationDateKey",
        },
        "names": {"fileCreationDate", "fileModificationDate"},
        "reasons": {"DDA9.1", "C617.1", "3B52.1", "0A2A.1"},
    },
    "NSPrivacyAccessedAPICategorySystemBootTime": {
        "symbols": {"mach_absolute_time"},
        "names": {"systemUptime"},
        "reasons": {"35F9.1", "8FFB.1", "3D61.1"},
    },
    "NSPrivacyAccessedAPICategoryDiskSpace": {
        "symbols": {
            "statfs", "statvfs", "fstatfs", "fstatvfs",
            "getattrlist", "fgetattrlist", "getattrlistat",
            "NSURLVolumeAvailableCapacityKey",
            "NSURLVolumeAvailableCapacityForImportantUsageKey",
            "NSURLVolumeAvailableCapacityForOpportunisticUsageKey",
            "NSURLVolumeTotalCapacityKey",
            "NSFileSystemFreeSize", "NSFileSystemSize",
        },
        "names": set(),
        "reasons": {"85F4.1", "E174.1", "7D9E.1", "B728.1"},
    },
    "NSPrivacyAccessedAPICategoryActiveKeyboards": {
        "symbols": set(),
        "names": {"activeInputModes"},
        "reasons": {"3EC4.1", "54BD.1"},
    },
    "NSPrivacyAccessedAPICategoryUserDefaults": {
        "symbols": {"OBJC_CLASS_$_NSUserDefaults"},
        "names": {"NSUserDefaults", "standardUserDefaults"},
        "reasons": {"CA92.1", "1C8F.1", "C56D.1", "AC6B.1"},
    },
}


def imported_symbols(binary: Path) -> set[str]:
    """The undefined symbols of a Mach-O binary, without the leading
    underscore or a `$` variant suffix such as `$INODE64`."""
    nm = os.environ.get("NM", "nm")
    result = subprocess.run([nm, "-u", "-j", str(binary)], capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(f"{nm} could not read {binary}: {result.stderr.strip()}")
    symbols = set()
    for line in result.stdout.splitlines():
        line = line.strip()
        # A universal binary lists each architecture under a heading.
        if not line or line.endswith(":"):
            continue
        name = line[1:] if line.startswith("_") else line
        if not name.startswith("OBJC_"):
            name = name.split("$", 1)[0]
        symbols.add(name)
    return symbols


def named(binary: Path, names: set[str]) -> set[str]:
    """Which of `names` the binary holds as a whole C string, as Objective-C
    method and class names are stored."""
    data = binary.read_bytes()
    return {name for name in names if b"\0" + name.encode() + b"\0" in data}


def used_categories(binary: Path) -> dict[str, set[str]]:
    """The required reason categories a binary uses, with the APIs found."""
    symbols = imported_symbols(binary)
    every_name = set().union(*(category["names"] for category in CATEGORIES.values()))
    names = named(binary, every_name)
    used = {}
    for category, apis in CATEGORIES.items():
        found = (apis["symbols"] & symbols) | (apis["names"] & names)
        if found:
            used[category] = found
    return used


def declared_categories(manifest: Path) -> tuple[dict[str, list[str]], list[str]]:
    """The categories a privacy manifest declares with their reasons, and what
    is wrong with the manifest itself."""
    problems = []
    try:
        content = plistlib.loads(manifest.read_bytes())
    except (OSError, plistlib.InvalidFileException, ValueError) as error:
        return {}, [f"{manifest} is not a property list: {error}"]
    if not isinstance(content, dict):
        return {}, [f"{manifest} is not a dictionary"]
    if not isinstance(content.get("NSPrivacyTracking"), bool):
        problems.append(f"{manifest} does not say whether the app tracks (NSPrivacyTracking)")
    elif content["NSPrivacyTracking"] and not content.get("NSPrivacyTrackingDomains"):
        problems.append(f"{manifest} tracks but names no NSPrivacyTrackingDomains")
    for entry in content.get("NSPrivacyCollectedDataTypes", []):
        kind = entry.get("NSPrivacyCollectedDataType") if isinstance(entry, dict) else None
        purposes = entry.get("NSPrivacyCollectedDataTypePurposes") if isinstance(entry, dict) else None
        if (
            not isinstance(kind, str) or not kind.startswith("NSPrivacyCollectedDataType")
            or not isinstance(entry.get("NSPrivacyCollectedDataTypeLinked"), bool)
            or not isinstance(entry.get("NSPrivacyCollectedDataTypeTracking"), bool)
            or not purposes or not all(
                isinstance(purpose, str) and purpose.startswith("NSPrivacyCollectedDataTypePurpose")
                for purpose in purposes)
        ):
            problems.append(f"{manifest} describes collected data incompletely: {entry!r}")
        elif entry["NSPrivacyCollectedDataTypeTracking"] and content.get("NSPrivacyTracking") is not True:
            problems.append(f"{manifest} uses {kind} for tracking but says the app doesn't track")
    declared = {}
    for entry in content.get("NSPrivacyAccessedAPITypes", []):
        category = entry.get("NSPrivacyAccessedAPIType") if isinstance(entry, dict) else None
        reasons = entry.get("NSPrivacyAccessedAPITypeReasons", []) if isinstance(entry, dict) else []
        if category not in CATEGORIES:
            problems.append(f"{manifest} declares an unknown category {category!r}")
            continue
        if category in declared:
            problems.append(f"{manifest} declares {category} twice")
        if not reasons:
            problems.append(f"{manifest} gives no reason for {category}")
        wrong = [reason for reason in reasons if reason not in CATEGORIES[category]["reasons"]]
        if wrong:
            problems.append(f"{manifest} gives {category} reasons it does not take: {', '.join(wrong)}")
        declared[category] = reasons
    return declared, problems


def bundles(app: Path) -> list[tuple[Path, Path]]:
    """The app and the frameworks and extensions it embeds, each with its
    binary."""
    found = []
    for bundle in [app, *sorted(app.glob("Frameworks/*.framework")), *sorted(app.glob("PlugIns/*.appex"))]:
        info = bundle / "Info.plist"
        executable = None
        if info.is_file():
            executable = plistlib.loads(info.read_bytes()).get("CFBundleExecutable")
        binary = bundle / (executable or bundle.stem)
        if not binary.is_file():
            raise SystemExit(f"{bundle} has no binary at {binary.name}")
        found.append((bundle, binary))
    return found


def check(app: Path) -> list[str]:
    problems = []
    for bundle, binary in bundles(app):
        manifest = bundle / MANIFEST
        used = used_categories(binary)
        # The app always ships a manifest; a framework or extension needs one
        # once it uses such an API.
        if not manifest.is_file():
            if bundle == app or used:
                problems.append(f"{bundle.name} has no {MANIFEST}" + (
                    "; it uses " + ", ".join(sorted(used)) if used else ""))
            continue
        declared, manifest_problems = declared_categories(manifest)
        problems += manifest_problems
        for category, apis in sorted(used.items()):
            if category not in declared:
                problems.append(
                    f"{bundle.name} uses {', '.join(sorted(apis))} but its {MANIFEST} "
                    f"does not declare {category}")
        for category in sorted(set(declared) - set(used)):
            print(f"note: {bundle.name} declares {category}, which its binary no longer seems to use")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("app", type=Path, help="the built .app bundle")
    arguments = parser.parse_args()
    problems = check(arguments.app)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        return 1
    print(f"{arguments.app.name} declares every required reason API it uses")
    return 0


if __name__ == "__main__":
    sys.exit(main())
