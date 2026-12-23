#!/usr/bin/env python3
"""The Apple-style look of the iOS app, as the framework the app carries.

The look is the app built again in that look (src/system_look.rs). iOS takes
code beside the program only as a framework, so that is how the app carries
it. The program loads the framework when Settings chose that look, and never
otherwise.

  deployment-target
      Print the iOS version the app is built for (platform/ios/project.yml),
      which the framework must be built for as well.
  install-name
      Print the name the library must give itself when it is linked.
  assemble LIBRARY FRAMEWORK --short-version V --build-version B [--simulator]
      Make FRAMEWORK from the library scripts/build-ios-look.sh built, once
      the library is what the program can load.
  check APP
      Check the framework in a built app against the app it is for.

`assemble` and `check` read the binaries with otool and nm, or the programs
OTOOL and NM name.
"""

import argparse
import os
import plistlib
import re
import shutil
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parent.parent
NAME = "FlectarMailLook"
BUNDLE_ID = "com.flectar.mail.look"
# The name the library gives itself, which is its place in an app.
INSTALL_NAME = f"@rpath/{NAME}.framework/{NAME}"
# What the program calls to start the app from the library.
ENTRY = "_flectar_mail_look_main"
SYSTEM_LIBRARIES = ("/System/Library/", "/usr/lib/")
PRIVACY_MANIFEST = "PrivacyInfo.xcprivacy"
# The keys of the app's Info.plist that the framework repeats: one build
# makes both, for the same devices.
SHARED_KEYS = ("CFBundleShortVersionString", "CFBundleVersion", "MinimumOSVersion", "CFBundleSupportedPlatforms")


def deployment_target() -> str:
    project = (ROOT / "platform/ios/project.yml").read_text()
    targets = re.findall(r'^\s*deploymentTarget: "([0-9.]+)"\s*$', project, re.M)
    if len(targets) != 1:
        raise ValueError(f"platform/ios/project.yml names {len(targets)} deployment targets, not one")
    return targets[0]


def own_classes() -> list[str]:
    """The Objective-C classes the app's own bridges define, as build.rs
    finds them to name them anew in the look's build."""
    classes = []
    for source in sorted((ROOT / "platform/ios").glob("*.m")):
        classes += re.findall(r"^@implementation (\w+)", source.read_text(), re.M)
    return classes


def assemble(library: Path, framework: Path, short_version: str, build_version: str, simulator: bool) -> None:
    if framework.name != f"{NAME}.framework":
        raise ValueError(f"The framework is {NAME}.framework, not {framework.name}")
    if not library.is_file():
        raise ValueError(f"{library} is missing")
    problems = library_problems(library)
    if problems:
        raise ValueError("\n".join(problems))
    if framework.exists():
        shutil.rmtree(framework)
    framework.mkdir(parents=True)
    binary = framework / NAME
    shutil.copyfile(library, binary)
    binary.chmod(0o755)
    (framework / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleDevelopmentRegion": "en",
        "CFBundleExecutable": NAME,
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleName": NAME,
        "CFBundlePackageType": "FMWK",
        "CFBundleShortVersionString": short_version,
        "CFBundleVersion": build_version,
        "CFBundleSupportedPlatforms": ["iPhoneSimulator" if simulator else "iPhoneOS"],
        "MinimumOSVersion": deployment_target(),
    }))
    # The same code as the app's, so the same reasons for the APIs the App
    # Store asks about (scripts/check-ios-privacy-manifest.py).
    shutil.copyfile(ROOT / "platform/ios" / PRIVACY_MANIFEST, framework / PRIVACY_MANIFEST)


def _run(tool: str, *arguments: str) -> str:
    program = os.environ.get(tool.upper(), tool)
    result = subprocess.run([program, *arguments], capture_output=True, text=True)
    if result.returncode != 0:
        raise ValueError(f"{program} could not read {arguments[-1]}: {result.stderr.strip()}")
    return result.stdout


def _load_commands(binary: Path) -> list[tuple[str, str]]:
    """The fields `otool -l` prints, in order, as name and value."""
    fields = []
    for line in _run("otool", "-l", str(binary)).splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2:
            fields.append((parts[0], parts[1].strip()))
    return fields


def class_count(fields: list[tuple[str, str]]) -> int:
    """How many Objective-C classes a binary defines: one pointer each in
    its class list."""
    section = None
    for name, value in fields:
        if name == "sectname":
            section = value
        elif name == "size" and section == "__objc_classlist":
            return int(value, 16) // 8
    return 0


def built_for(fields: list[tuple[str, str]]) -> tuple[str, str] | None:
    """The system and its oldest version a binary is built for."""
    command = None
    platform = None
    for name, value in fields:
        if name == "cmd":
            command = value
        elif command == "LC_BUILD_VERSION" and name == "platform":
            platform = value
        elif command == "LC_BUILD_VERSION" and name == "minos" and platform is not None:
            return platform, value
    return None


def install_name(binary: Path) -> str | None:
    lines = _run("otool", "-D", str(binary)).splitlines()
    return lines[1].strip() if len(lines) > 1 else None


def dependencies(binary: Path) -> list[str]:
    return [line.split(" (", 1)[0].strip() for line in _run("otool", "-L", str(binary)).splitlines()[1:]
            if line.strip()]


def exports(binary: Path) -> set[str]:
    return {line.strip() for line in _run("nm", "-g", "-U", "-j", str(binary)).splitlines() if line.strip()}


def library_problems(binary: Path) -> list[str]:
    """What keeps the program from loading a library from the framework."""
    problems = []
    if install_name(binary) != INSTALL_NAME:
        problems.append(f"{binary.name} is named {install_name(binary)!r}, not {INSTALL_NAME}")
    if ENTRY not in exports(binary):
        problems.append(f"{binary.name} doesn't export {ENTRY}, which the program calls")
    for dependency in dependencies(binary):
        if dependency != INSTALL_NAME and not dependency.startswith(SYSTEM_LIBRARIES):
            problems.append(f"{binary.name} needs {dependency}, which the app doesn't carry")
    return problems


def check(app: Path) -> list[str]:
    info = plistlib.loads((app / "Info.plist").read_bytes())
    program = app / info.get("CFBundleExecutable", "")
    framework = app / "Frameworks" / f"{NAME}.framework"
    binary = framework / NAME
    if not program.is_file() or program == app:
        return [f"{app.name} has no program"]
    if not binary.is_file():
        return [f"{app.name} has no {NAME}.framework"]
    problems = []
    if not (framework / "Info.plist").is_file():
        return [f"{NAME}.framework has no Info.plist"]
    look = plistlib.loads((framework / "Info.plist").read_bytes())
    expected = {"CFBundleExecutable": NAME, "CFBundleIdentifier": BUNDLE_ID, "CFBundlePackageType": "FMWK",
                **{key: info.get(key) for key in SHARED_KEYS}}
    for key, value in expected.items():
        if look.get(key) != value:
            problems.append(f"{NAME}.framework has {key} {look.get(key)!r}, and the app needs {value!r}")
    if not (framework / PRIVACY_MANIFEST).is_file():
        problems.append(f"{NAME}.framework has no {PRIVACY_MANIFEST}")
    problems += library_problems(binary)

    program_fields = _load_commands(program)
    look_fields = _load_commands(binary)
    if built_for(look_fields) is None or built_for(look_fields) != built_for(program_fields):
        problems.append(f"{NAME} is built for {built_for(look_fields)}, the program for {built_for(program_fields)}")
    # One process holds the program and the framework, and the Objective-C
    # runtime keeps one class under a name. build.rs names the classes of
    # platform/ios anew in the look's build. A class from anywhere else
    # would come twice under one name, and it would show here as one more.
    own = len(own_classes())
    for name, fields in ((program.name, program_fields), (NAME, look_fields)):
        if class_count(fields) != own:
            problems.append(
                f"{name} defines {class_count(fields)} Objective-C classes, and platform/ios has {own}: "
                "every class but those is defined twice once the program loads the framework")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("deployment-target")
    commands.add_parser("install-name")
    make = commands.add_parser("assemble")
    make.add_argument("library", type=Path)
    make.add_argument("framework", type=Path)
    make.add_argument("--short-version", required=True)
    make.add_argument("--build-version", required=True)
    make.add_argument("--simulator", action="store_true")
    verify = commands.add_parser("check")
    verify.add_argument("app", type=Path)
    arguments = parser.parse_args()

    if arguments.command == "deployment-target":
        print(deployment_target())
    elif arguments.command == "install-name":
        print(INSTALL_NAME)
    elif arguments.command == "assemble":
        assemble(arguments.library, arguments.framework, arguments.short_version, arguments.build_version,
                 arguments.simulator)
        print(f"Made {arguments.framework}")
    else:
        problems = check(arguments.app)
        for problem in problems:
            print(problem, file=sys.stderr)
        if problems:
            return 1
        print(f"{arguments.app.name} carries the Apple-style look as {NAME}.framework")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, plistlib.InvalidFileException) as error:
        sys.exit(str(error))
