#!/usr/bin/env python3
"""Small steps of the App Store export, kept here so tests can run them.

  build-number VERSION RUN ATTEMPT
      The CFBundleVersion of an App Store upload: the Android version code of
      VERSION, then the workflow's run number and attempt, as in
      1001002.1234.1. Each upload gets its own, and they only grow: a later
      release has a higher code, and a later run of one version a higher run
      number. The sideloading IPA keeps the bare version code. Run numbers
      restart if native-platforms.yml is renamed, so keep its name.
  export-options OUTPUT --team TEAM --profile UUID --destination export|upload [--internal-only]
      Write the -exportOptionsPlist for xcodebuild -exportArchive: App Store
      Connect distribution, signed by hand with the Apple Distribution
      certificate and the given profile. --internal-only marks the build for
      internal TestFlight testers only.
  prepare-archive ARCHIVE --build-version BUILD
      Set the App Store build number in the archived app and the archive
      before it is signed. BUILD must start with the version code the archive
      was built with, so an earlier run's archive gets a number of its own
      version.
  check-app APP --team TEAM --build-version BUILD --entitlements FILE --profile-uuid UUID
      Check the exported app: this App ID, no debugging entitlement, the
      embedded profile, the build number and the license notices
      (scripts/ios-release.py). FILE holds the entitlements codesign printed.

docs/ios-app-store.md describes the job that runs them.
"""

import argparse
import importlib.util
from pathlib import Path
import plistlib
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parent.parent
BUNDLE_ID = "com.flectar.mail"
APP_NAME = "FlectarMail.app"
# The options this writes. scripts/check-ios-export-options.sh checks them
# against `xcodebuild -help` on the Xcode that CI uses.
OPTION_KEYS = (
    "destination", "manageAppVersionAndBuildNumber", "method", "provisioningProfiles", "signingCertificate",
    "signingStyle", "teamID", "testFlightInternalTestingOnly", "uploadSymbols",
)


def _version_code():
    spec = importlib.util.spec_from_file_location("android_version_code", ROOT / "scripts/android-version-code.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.version_code


def _license_files():
    spec = importlib.util.spec_from_file_location("ios_release", ROOT / "scripts/ios-release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.LICENSE_FILES


def build_number(version: str, run: int, attempt: int) -> str:
    if run < 1 or attempt < 1:
        raise ValueError("The run number and attempt start at 1.")
    return f"{_version_code()(version)}.{run}.{attempt}"


def export_options(team: str, profile: str, destination: str, internal_only: bool) -> dict:
    if destination not in ("export", "upload"):
        raise ValueError("The destination is export or upload.")
    return {
        "method": "app-store-connect",
        "destination": destination,
        "signingStyle": "manual",
        "signingCertificate": "Apple Distribution",
        "teamID": team,
        "provisioningProfiles": {BUNDLE_ID: profile},
        # The build number comes from prepare-archive; Xcode mustn't change it.
        "manageAppVersionAndBuildNumber": False,
        "uploadSymbols": True,
        "testFlightInternalTestingOnly": internal_only,
    }


def _read(path: Path) -> tuple[dict, object]:
    data = path.read_bytes()
    form = plistlib.FMT_BINARY if data.startswith(b"bplist") else plistlib.FMT_XML
    return plistlib.loads(data), form


def prepare_archive(archive: Path, build: str) -> None:
    info_path = archive / "Info.plist"
    app_info_path = archive / "Products/Applications" / APP_NAME / "Info.plist"
    info, info_form = _read(info_path)
    app_info, app_form = _read(app_info_path)
    if app_info.get("CFBundleIdentifier") != BUNDLE_ID:
        raise ValueError(f"The archived app is {app_info.get('CFBundleIdentifier')!r}, not {BUNDLE_ID}.")
    # https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds
    xcode = str(app_info.get("DTXcode", ""))
    if not xcode.isdigit() or int(xcode) < 2600:
        raise ValueError(f"The app was built with Xcode {xcode or 'unknown'}; App Store Connect takes only "
                         "iOS apps built with Xcode 26 or later.")
    built = str(app_info.get("CFBundleVersion", ""))
    if build.split(".")[0] != built:
        raise ValueError(f"The archive is build {built or 'unknown'}, so its App Store build number must start "
                         f"with {built}, not {build}.")
    app_info["CFBundleVersion"] = build
    properties = info.get("ApplicationProperties")
    if not isinstance(properties, dict):
        raise ValueError(f"{info_path} has no ApplicationProperties; is it an app archive?")
    properties["CFBundleVersion"] = build
    app_info_path.write_bytes(plistlib.dumps(app_info, fmt=app_form))
    info_path.write_bytes(plistlib.dumps(info, fmt=info_form))


def check_app(app: Path, team: str, build: str, entitlements: Path, profile_uuid: str) -> list[str]:
    problems = []
    info, _ = _read(app / "Info.plist")
    if info.get("CFBundleIdentifier") != BUNDLE_ID:
        problems.append(f"the bundle ID is {info.get('CFBundleIdentifier')!r}")
    if info.get("CFBundleVersion") != build:
        problems.append(f"the build number is {info.get('CFBundleVersion')!r}, not {build}")
    granted = plistlib.loads(entitlements.read_bytes()) if entitlements.stat().st_size else {}
    if granted.get("application-identifier") != f"{team}.{BUNDLE_ID}":
        problems.append(f"its App ID entitlement is {granted.get('application-identifier')!r}")
    if granted.get("com.apple.developer.team-identifier") != team:
        problems.append(f"its team entitlement is {granted.get('com.apple.developer.team-identifier')!r}")
    if granted.get("get-task-allow"):
        problems.append("it allows debugging (get-task-allow)")
    profile = app / "embedded.mobileprovision"
    if not profile.is_file():
        problems.append("it has no embedded.mobileprovision")
    elif profile_uuid.encode() not in profile.read_bytes():
        problems.append(f"its embedded profile isn't {profile_uuid}")
    # The notices the sideloading IPA must carry, which the export keeps.
    for name in _license_files():
        if not (app / name).is_file():
            problems.append(f"it lacks {name}")
    return problems


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    number = commands.add_parser("build-number")
    number.add_argument("version")
    number.add_argument("run", type=int)
    number.add_argument("attempt", type=int)
    options = commands.add_parser("export-options")
    options.add_argument("output", type=Path)
    options.add_argument("--team", required=True)
    options.add_argument("--profile", required=True)
    options.add_argument("--destination", required=True)
    options.add_argument("--internal-only", action="store_true")
    archive = commands.add_parser("prepare-archive")
    archive.add_argument("archive", type=Path)
    archive.add_argument("--build-version", required=True)
    check = commands.add_parser("check-app")
    check.add_argument("app", type=Path)
    check.add_argument("--team", required=True)
    check.add_argument("--build-version", required=True)
    check.add_argument("--entitlements", type=Path, required=True)
    check.add_argument("--profile-uuid", required=True)
    args = parser.parse_args()

    if args.command == "build-number":
        print(build_number(args.version, args.run, args.attempt))
    elif args.command == "export-options":
        args.output.write_bytes(plistlib.dumps(
            export_options(args.team, args.profile, args.destination, args.internal_only)))
    elif args.command == "prepare-archive":
        prepare_archive(args.archive, args.build_version)
    else:
        problems = check_app(args.app, args.team, args.build_version, args.entitlements, args.profile_uuid)
        for problem in problems:
            print(f"The exported app is wrong: {problem}.", file=sys.stderr)
        if problems:
            raise SystemExit(1)
        print(f"{args.app.name}: App ID {args.team}.{BUNDLE_ID}, build {args.build_version}, "
              f"profile {args.profile_uuid}, marked as an App Store copy.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, plistlib.InvalidFileException) as error:
        raise SystemExit(str(error)) from error
