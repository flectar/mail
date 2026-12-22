#!/usr/bin/env python3
"""Exercise the scripts that build the iOS app's Apple-style look and put it
into the app, on stand-ins for the Apple tools, and check what they take from
the iOS project."""

import importlib.util
import json
import os
import plistlib
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
SCRIPT = SCRIPTS / "ios-look-framework.py"
spec = importlib.util.spec_from_file_location("ios_look_framework", SCRIPT)
look = importlib.util.module_from_spec(spec)
spec.loader.exec_module(look)
release_spec = importlib.util.spec_from_file_location("ios_release", SCRIPTS / "ios-release.py")
ios_release = importlib.util.module_from_spec(release_spec)
release_spec.loader.exec_module(ios_release)

# Print what the test says of a binary of this name, as otool would for one
# flag.
FAKE_OTOOL = """#!/bin/sh
for last; do :; done
said="$FAKES/$(basename "$last")"
case "$1" in
  -l) cat "$said.load-commands" ;;
  -D) cat "$said.install-name" ;;
  -L) cat "$said.libraries" ;;
  *) exit 2 ;;
esac
"""
# Print the symbols the test says a binary exports, as `nm -g -U -j` would.
# The stand-ins import nothing, which is what `nm -u` lists. Without a flag,
# print the names the binary or its dSYM still holds.
FAKE_NM = """#!/bin/sh
for last; do :; done
case "$1" in
  -u) ;;
  /*|[!-]*) sed -n 's/^name /0000000000004000 t /p' "$last" ;;
  *) cat "$FAKES/$(basename "$last").exports" ;;
esac
"""
# Leave what `cargo rustc` leaves for the look: a library named as the
# arguments ask. A binary's text stands for its build: the build's UUID, then
# the names and the sources it holds.
FAKE_CARGO = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
arguments = sys.argv[1:]
Path(os.environ["FAKES"], "cargo.json").write_text(json.dumps({
    "arguments": arguments,
    "environment": {name: value for name, value in os.environ.items()
                    if name.startswith(("CARGO_PROFILE_", "IPHONEOS_"))},
}))
library = Path("target", arguments[arguments.index("--target") + 1], "release/libflectar_mail.dylib")
library.parent.mkdir(parents=True, exist_ok=True)
library.write_text("build one\\n" + os.environ.get("FAKE_SYMBOLS", "name __RNv12flectar_mail4main\\n"))
name = next(argument.split("-install_name,", 1)[1] for argument in arguments if "-install_name," in argument)
said = Path(os.environ["FAKES"], library.name)
Path(f"{said}.install-name").write_text(f"{library}:\\n{name}\\n")
Path(f"{said}.libraries").write_text(f"{library}:\\n\\t{name} (compatibility version 0.0.0, current version 0.0.0)\\n")
Path(f"{said}.exports").write_text("_flectar_mail_look_main\\n")
"""
# The build of a binary or of a dSYM, as `dwarfdump --uuid` prints it, or the
# sources its line tables name.
FAKE_DWARFDUMP = """#!/bin/sh
for last; do :; done
if [ -d "$last" ]; then last="$(echo "$last"/Contents/Resources/DWARF/*)"; fi
case "$1" in
  --uuid) printf 'UUID: %s (arm64) %s\\n' "$(head -1 "$last" | tr ' ' '-')" "$last" ;;
  --show-sources) sed -n 's/^source //p' "$last" ;;
  *) exit 2 ;;
esac
"""
# Write a dSYM with all a binary holds, called as `dsymutil BINARY -o DSYM`.
FAKE_DSYMUTIL = """#!/bin/sh
[ "$2" = -o ] || exit 2
mkdir -p "$3/Contents/Resources/DWARF"
sed "1s/.*/${FAKE_DSYM_BUILD:-build one}/" "$1" > "$3/Contents/Resources/DWARF/$(basename "$1")"
"""
# A toolchain whose rust-objcopy leaves a binary only its build and says how
# it was called.
FAKE_RUSTC = """#!/bin/sh
case "$2" in
  sysroot) echo "$FAKES/toolchain" ;;
  host-tuple) echo aarch64-apple-darwin ;;
  *) exit 2 ;;
esac
"""
FAKE_OBJCOPY = """#!/bin/sh
[ "$DYLD_FALLBACK_LIBRARY_PATH" = "$FAKES/toolchain/lib" ] || exit 1
[ "$1" = --version ] && exit 0
echo "$1" >> "$FAKES/stripped"
head -1 "$2" > "$2.new" && cat "$2.new" > "$2" && rm "$2.new"
"""
# macOS's ditto as package-ios.sh calls it, which zips a folder with its name.
FAKE_DITTO = """#!/usr/bin/env python3
import shutil
import sys
from pathlib import Path
assert sys.argv[1:5] == ["-c", "-k", "--sequesterRsrc", "--keepParent"], sys.argv
source = Path(sys.argv[5])
shutil.make_archive(sys.argv[6].removesuffix(".zip"), "zip", source.parent, source.name)
"""
SYSTEM_LIBRARY = "/System/Library/Frameworks/UIKit.framework/UIKit"


def describe(fakes, binary, classes, install_name=None, exports=(), libraries=(SYSTEM_LIBRARY,), **built_for):
    """Say what the stand-in tools print of a binary."""
    if not binary.exists():
        binary.write_bytes(b"program")
        binary.chmod(0o755)
    said = fakes / binary.name
    Path(f"{said}.load-commands").write_text(load_commands(classes, **built_for))
    Path(f"{said}.install-name").write_text(f"{binary}:\n" + (f"{install_name}\n" if install_name else ""))
    named = [install_name, *libraries] if install_name else list(libraries)
    Path(f"{said}.libraries").write_text(f"{binary}:\n" + "".join(
        f"\t{library} (compatibility version 1.0.0, current version 1.0.0)\n" for library in named))
    Path(f"{said}.exports").write_text("".join(f"{symbol}\n" for symbol in exports))


def stand_ins(root, **tools):
    """Put the stand-in tools into a folder and return the environment that
    finds them first."""
    fakes = root / "fakes"
    fakes.mkdir()
    for name, text in tools.items():
        tool = fakes / name
        tool.write_text(text)
        tool.chmod(0o755)
    environment = {**os.environ, "FAKES": str(fakes), "PATH": f"{fakes}{os.pathsep}{os.environ['PATH']}"}
    for name in ("OTOOL", "NM", "CARGO_TARGET_DIR", "CARGO_PROFILE_RELEASE_DEBUG", "SOURCE_DATE_EPOCH"):
        environment.pop(name, None)
    return fakes, environment


def load_commands(classes, platform="2", minos="17.0"):
    """The parts of `otool -l` the check reads, in otool's form."""
    return f"""Load command 0
      cmd LC_SEGMENT_64
  cmdsize 232
  segname __DATA_CONST
Section
  sectname __const
   segname __DATA_CONST
      addr 0x0000000100008000
      size 0x0000000000000040
Section
  sectname __objc_classlist
   segname __DATA_CONST
      addr 0x0000000100008040
      size 0x{classes * 8:016x}
    offset 32832
Load command 1
       cmd LC_BUILD_VERSION
   cmdsize 32
  platform {platform}
       sdk 26.2
     minos {minos}
    ntools 1
"""


class LookFramework(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.fakes, self.environment = stand_ins(self.root, otool=FAKE_OTOOL, nm=FAKE_NM)
        self.app = self.root / "FlectarMail.app"
        self.app.mkdir()
        self.info = {
            "CFBundleExecutable": "FlectarMail",
            "CFBundleIdentifier": "com.flectar.mail",
            "CFBundleShortVersionString": "0.1.0",
            "CFBundleVersion": "1001002",
            "CFBundleSupportedPlatforms": ["iPhoneOS"],
            "MinimumOSVersion": look.deployment_target(),
        }
        (self.app / "Info.plist").write_bytes(plistlib.dumps(self.info))
        self.program = self.app / "FlectarMail"
        self.framework = self.app / "Frameworks" / f"{look.NAME}.framework"
        self.binary = self.framework / look.NAME
        self.classes = len(look.own_classes())
        self.library = self.root / "libflectar_mail.dylib"
        self.describe(self.library, self.classes, install_name=look.INSTALL_NAME, exports=[look.ENTRY])
        self.run_script("assemble", self.library, self.framework, "--short-version", "0.1.0",
                        "--build-version", "1001002", check=True)
        self.describe(self.program, self.classes)
        self.describe(self.binary, self.classes, install_name=look.INSTALL_NAME, exports=[look.ENTRY])

    def describe(self, binary, classes, **said):
        describe(self.fakes, binary, classes, **said)

    def run_script(self, *arguments, check=False):
        result = subprocess.run([sys.executable, str(SCRIPT), *map(str, arguments)], env=self.environment,
                                capture_output=True, text=True)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def problems(self):
        result = self.run_script("check", self.app)
        self.assertEqual(result.returncode, 1, result.stdout)
        return result.stderr

    def test_the_framework_made_for_an_app_passes(self):
        result = self.run_script("check", self.app, check=True)
        self.assertIn(f"{look.NAME}.framework", result.stdout)
        made = plistlib.loads((self.framework / "Info.plist").read_bytes())
        self.assertEqual(made["CFBundlePackageType"], "FMWK")
        self.assertEqual(made["CFBundleIdentifier"], look.BUNDLE_ID)
        self.assertNotEqual(made["CFBundleIdentifier"], self.info["CFBundleIdentifier"])
        self.assertTrue(os.access(self.binary, os.X_OK))
        # The same code as the app's has the same reasons for its APIs.
        self.assertEqual((self.framework / look.PRIVACY_MANIFEST).read_bytes(),
                         (ROOT / "platform/ios" / look.PRIVACY_MANIFEST).read_bytes())

    def test_an_app_without_the_framework_fails(self):
        self.binary.unlink()
        self.assertIn(f"has no {look.NAME}.framework", self.problems())

    def test_a_framework_of_another_build_fails(self):
        (self.app / "Info.plist").write_bytes(plistlib.dumps({**self.info, "CFBundleVersion": "1001003"}))
        self.assertIn("CFBundleVersion '1001002', and the app needs '1001003'", self.problems())

    def test_a_simulator_framework_in_a_device_app_fails(self):
        self.describe(self.binary, self.classes, install_name=look.INSTALL_NAME, exports=[look.ENTRY], platform="7")
        self.assertIn("is built for ('7', '17.0'), the program for ('2', '17.0')", self.problems())

    def test_a_library_named_for_another_place_fails(self):
        self.describe(self.binary, self.classes, install_name="/tmp/libflectar_mail.dylib", exports=[look.ENTRY])
        self.assertIn(f"not {look.INSTALL_NAME}", self.problems())

    def test_a_library_without_the_entry_fails(self):
        self.describe(self.binary, self.classes, install_name=look.INSTALL_NAME, exports=["_other"])
        self.assertIn(f"doesn't export {look.ENTRY}", self.problems())

    def test_a_library_the_app_does_not_carry_fails(self):
        self.describe(self.binary, self.classes, install_name=look.INSTALL_NAME, exports=[look.ENTRY],
                      libraries=(SYSTEM_LIBRARY, "/usr/lib/libobjc.A.dylib", "@rpath/libother.dylib"))
        problems = self.problems()
        self.assertIn("needs @rpath/libother.dylib", problems)
        self.assertNotIn("libobjc", problems)

    def test_a_class_from_outside_the_bridges_fails(self):
        self.describe(self.program, self.classes + 1)
        self.describe(self.binary, self.classes + 1, install_name=look.INSTALL_NAME, exports=[look.ENTRY])
        problems = self.problems()
        self.assertIn(f"FlectarMail defines {self.classes + 1} Objective-C classes", problems)
        self.assertIn(f"{look.NAME} defines {self.classes + 1} Objective-C classes", problems)

    def test_the_framework_can_be_made_for_the_simulator(self):
        self.run_script("assemble", self.library, self.framework, "--short-version", "0.1.0",
                        "--build-version", "1001002", "--simulator", check=True)
        made = plistlib.loads((self.framework / "Info.plist").read_bytes())
        self.assertEqual(made["CFBundleSupportedPlatforms"], ["iPhoneSimulator"])

    def test_a_library_the_program_cannot_load_makes_no_framework(self):
        # As Cargo names a library it links without the name the build gives.
        self.describe(self.library, self.classes, install_name="/build/deps/libflectar_mail.dylib", exports=[])
        result = self.run_script("assemble", self.library, self.root / "other" / f"{look.NAME}.framework",
                                 "--short-version", "0.1.0", "--build-version", "1001002")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"not {look.INSTALL_NAME}", result.stderr)
        self.assertIn(f"doesn't export {look.ENTRY}", result.stderr)
        self.assertFalse((self.root / "other").exists())

    def test_the_names_the_build_needs_are_printed(self):
        self.assertEqual(self.run_script("install-name", check=True).stdout.strip(), look.INSTALL_NAME)
        self.assertEqual(self.run_script("deployment-target", check=True).stdout.strip(), look.deployment_target())


class LookInTheApp(unittest.TestCase):
    """Run the real scripts that build the look and package the app with it."""

    VERSION = "0.1.0-beta.2"

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.fakes, self.environment = stand_ins(
            self.root, otool=FAKE_OTOOL, nm=FAKE_NM, cargo=FAKE_CARGO, dwarfdump=FAKE_DWARFDUMP, ditto=FAKE_DITTO,
            dsymutil=FAKE_DSYMUTIL, rustc=FAKE_RUSTC,
            # `codesign --display` fails for unsigned code.
            codesign="#!/bin/sh\nexit 1\n")
        objcopy = self.fakes / "toolchain/lib/rustlib/aarch64-apple-darwin/bin/rust-objcopy"
        objcopy.parent.mkdir(parents=True)
        objcopy.write_text(FAKE_OBJCOPY)
        objcopy.chmod(0o755)
        for name in ("build-ios-look.sh", "split-ios-symbols.sh", "package-ios.sh", "ios-look-framework.py", "ios-release.py",
                     "android-version-code.py", "check-ios-privacy-manifest.py"):
            (self.root / "scripts").mkdir(exist_ok=True)
            shutil.copy(SCRIPTS / name, self.root / "scripts" / name)
        (self.root / "platform/ios").mkdir(parents=True)
        for source in (ROOT / "platform/ios").iterdir():
            if source.suffix in (".m", ".yml", ".xcprivacy"):
                shutil.copy(source, self.root / "platform/ios" / source.name)
        self.stamp(self.VERSION)
        self.classes = len(look.own_classes())

    def stamp(self, version):
        (self.root / "Cargo.toml").write_text(f'[package]\nname = "flectar-mail"\nversion = "{version}"\n')

    def run_script(self, name, *arguments, **environment):
        return subprocess.run(["bash", f"scripts/{name}", *map(str, arguments)], cwd=self.root,
                              env={**self.environment, **environment}, capture_output=True, text=True)

    def build_look(self, *arguments, **environment):
        result = self.run_script("build-ios-look.sh", "look", *arguments, **environment)
        if result.returncode == 0:
            # The library in its framework is what Cargo left.
            for said in self.fakes.glob("libflectar_mail.dylib.*"):
                shutil.copy(said, self.fakes / f"{look.NAME}{said.suffix}")
            describe(self.fakes, self.root / "look" / f"{look.NAME}.framework" / look.NAME, self.classes,
                     install_name=look.INSTALL_NAME, exports=[look.ENTRY])
        return result

    def archive(self):
        """An archive as Xcode leaves it for the version in Cargo.toml."""
        archive = self.root / "built/FlectarMail.xcarchive"
        app = archive / "Products/Applications/FlectarMail.app"
        app.mkdir(parents=True)
        describe(self.fakes, app / "FlectarMail", self.classes)
        shutil.copy(ROOT / "platform/ios" / look.PRIVACY_MANIFEST, app / look.PRIVACY_MANIFEST)
        # The notices platform/ios/project.yml copies in, which packaging requires.
        for name in ios_release.LICENSE_FILES:
            (app / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name.removeprefix("Licenses/Flectar Mail/"), app / name)
        version = (self.root / "Cargo.toml").read_text().split('version = "')[1].split('"')[0]
        code = subprocess.run([sys.executable, "scripts/android-version-code.py", version], cwd=self.root,
                              capture_output=True, text=True, check=True).stdout.strip()
        (app / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleExecutable": "FlectarMail",
            "CFBundleIdentifier": "com.flectar.mail",
            "CFBundleShortVersionString": version.split("-")[0],
            "CFBundleVersion": code,
            "CFBundleSupportedPlatforms": ["iPhoneOS"],
            "MinimumOSVersion": look.deployment_target(),
        }, fmt=plistlib.FMT_BINARY))
        return archive

    def test_the_look_is_the_app_built_again_as_a_library(self):
        result = self.build_look()
        self.assertEqual(result.returncode, 0, result.stderr)
        cargo = json.loads((self.fakes / "cargo.json").read_text())
        # The features of the app's own build (platform/ios/build-with-cargo.sh)
        # and the look's.
        own = re.search(r"--features (\S+)", (ROOT / "platform/ios/build-with-cargo.sh").read_text()).group(1)
        self.assertEqual(cargo["arguments"], [
            "rustc", "--locked", "--release", "--target", "aarch64-apple-ios", "--lib", "--crate-type", "cdylib",
            "--no-default-features", "--features", f"{own},look-apple",
            "--", "-C", f"link-arg=-Wl,-install_name,{look.INSTALL_NAME}",
        ])
        self.assertEqual(cargo["environment"], {
            "IPHONEOS_DEPLOYMENT_TARGET": look.deployment_target(),
            "CARGO_PROFILE_RELEASE_DEBUG": "none",
            "CARGO_PROFILE_RELEASE_STRIP": "none",
        })
        framework = self.root / "look" / f"{look.NAME}.framework"
        # Stripped as the release profile strips a library, once its dSYM
        # had the names.
        self.assertEqual((framework / look.NAME).read_text(), "build one\n")
        self.assertEqual((self.fakes / "stripped").read_text(), "--discard-all\n")
        made = plistlib.loads((framework / "Info.plist").read_bytes())
        self.assertEqual((made["CFBundleShortVersionString"], made["CFBundleSupportedPlatforms"]),
                         ("0.1.0", ["iPhoneOS"]))
        symbols = self.root / "look" / f"{look.NAME}.framework.dSYM"
        self.assertEqual((symbols / "Contents/Resources/DWARF" / look.NAME).read_text(),
                         "build one\nname __RNv12flectar_mail4main\n")

    def test_the_look_builds_for_the_simulator(self):
        result = self.build_look("--simulator")
        self.assertEqual(result.returncode, 0, result.stderr)
        cargo = json.loads((self.fakes / "cargo.json").read_text())
        self.assertEqual(cargo["arguments"][3:5], ["--target", "aarch64-apple-ios-sim"])
        made = plistlib.loads((self.root / "look" / f"{look.NAME}.framework/Info.plist").read_bytes())
        self.assertEqual(made["CFBundleSupportedPlatforms"], ["iPhoneSimulator"])

    def test_a_dsym_of_another_build_fails(self):
        result = self.build_look(FAKE_DSYM_BUILD="build two")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("The dSYM describes another build than the binary (build-two, not build-one)", result.stderr)

    def test_a_dsym_without_the_names_of_the_app_fails(self):
        result = self.build_look(FAKE_SYMBOLS="name _sqlite3_open\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("names none of the functions in the app", result.stderr)
        self.assertFalse((self.fakes / "stripped").exists())

    def test_line_tables_that_were_asked_for_must_be_there(self):
        name = "name __RNv12flectar_mail4main\n"
        for sources, kept in ((f"source {self.root.resolve()}/src/lib.rs\n", True),
                              ("source /rustc/library/std/src/lib.rs\n", False), ("", False)):
            with self.subTest(sources=sources):
                result = self.build_look(CARGO_PROFILE_RELEASE_DEBUG="line-tables-only", FAKE_SYMBOLS=name + sources)
                cargo = json.loads((self.fakes / "cargo.json").read_text())
                self.assertEqual(cargo["environment"]["CARGO_PROFILE_RELEASE_DEBUG"], "line-tables-only")
                self.assertEqual(result.returncode == 0, kept, result.stderr)
                if not kept:
                    self.assertIn("has no line tables of the app", result.stderr)

    def test_a_missing_strip_tool_fails_before_the_build(self):
        shutil.rmtree(self.fakes / "toolchain")
        self.assertNotEqual(self.build_look().returncode, 0)
        self.assertFalse((self.fakes / "cargo.json").exists())

    def test_the_program_is_stripped_of_all_its_symbols(self):
        program = self.root / "FlectarMail"
        program.write_text("build one\nname __RNv12flectar_mail4main\n")
        result = self.run_script("split-ios-symbols.sh", "program", program, self.root / "out/FlectarMail.app.dSYM")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(program.read_text(), "build one\n")
        self.assertEqual((self.fakes / "stripped").read_text(), "--strip-all\n")
        self.assertIn("name ", (self.root / "out/FlectarMail.app.dSYM/Contents/Resources/DWARF/FlectarMail").read_text())
        # The app's own build links and strips the same way.
        build = (ROOT / "platform/ios/build-with-cargo.sh").read_text()
        self.assertIn("export CARGO_PROFILE_RELEASE_STRIP=none\n", build)
        self.assertIn('split-ios-symbols.sh" program "$TARGET_BUILD_DIR/$EXECUTABLE_PATH"', build)

    def test_the_app_is_packaged_with_its_look(self):
        self.assertEqual(self.build_look().returncode, 0)
        archive = self.archive()
        result = self.run_script("package-ios.sh", "out", "--archive", archive, "--look", "look")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"carries the Apple-style look as {look.NAME}.framework", result.stdout)
        self.assertIn("declares every required reason API it uses", result.stdout)
        # Crash reports of the look find its names beside the app's.
        self.assertTrue((archive / "dSYMs" / f"{look.NAME}.framework.dSYM/Contents/Resources/DWARF").is_dir())
        inside = f"Payload/FlectarMail.app/Frameworks/{look.NAME}.framework"
        with zipfile.ZipFile(self.root / "out/flectar-mail-ios-arm64.ipa") as ipa:
            self.assertEqual(ipa.read(f"{inside}/{look.NAME}"), b"build one\n")
            self.assertTrue(stat.S_IMODE(ipa.getinfo(f"{inside}/{look.NAME}").external_attr >> 16) & stat.S_IXUSR)
            self.assertIn(f"{inside}/Info.plist", ipa.namelist())
            self.assertIn(f"{inside}/{look.PRIVACY_MANIFEST}", ipa.namelist())
            self.assertFalse([name for name in ipa.namelist() if "dSYM" in name])
        # The archive the App Store job signs carries the look and its dSYM too.
        with zipfile.ZipFile(self.root / "out/flectar-mail-ios-archive.zip") as kept:
            self.assertEqual(kept.read(f"FlectarMail.xcarchive/Products/Applications/FlectarMail.app/Frameworks/"
                                       f"{look.NAME}.framework/{look.NAME}"), b"build one\n")
            self.assertTrue([name for name in kept.namelist()
                             if name.startswith(f"FlectarMail.xcarchive/dSYMs/{look.NAME}.framework.dSYM/")])

    def test_a_look_of_another_version_is_not_packaged(self):
        self.assertEqual(self.build_look().returncode, 0)
        self.stamp("0.1.0-beta.3")
        result = self.run_script("package-ios.sh", "out", "--archive", self.archive(), "--look", "look")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CFBundleVersion", result.stderr)
        self.assertFalse((self.root / "out/flectar-mail-ios-arm64.ipa").exists())

    def test_a_look_without_its_dsym_is_not_packaged(self):
        self.assertEqual(self.build_look().returncode, 0)
        shutil.rmtree(self.root / "look" / f"{look.NAME}.framework.dSYM")
        result = self.run_script("package-ios.sh", "out", "--archive", self.archive(), "--look", "look")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"holds no {look.NAME}.framework with its dSYM", result.stderr)
        self.assertFalse((self.root / "out/flectar-mail-ios-arm64.ipa").exists())

    def test_the_options_that_exclude_each_other_are_refused(self):
        for arguments in (("--archive-only", "--look", "look"), ("--archive-only", "--archive", "built"),
                          ("--unknown",), ("--look",)):
            with self.subTest(arguments=arguments):
                result = self.run_script("package-ios.sh", "out", *arguments)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Usage: package-ios.sh", result.stderr)
        result = self.run_script("build-ios-look.sh", "look", "--device")
        self.assertEqual(result.returncode, 2)
        self.assertIn("Usage: build-ios-look.sh", result.stderr)


class IosProject(unittest.TestCase):
    def test_the_deployment_target_is_the_one_the_lints_build_for(self):
        target = look.deployment_target()
        self.assertRegex(target, r"^\d+\.\d+$")
        lints = (ROOT / ".github/workflows/apple-lints.yml").read_text()
        self.assertEqual(set(re.findall(r'IPHONEOS_DEPLOYMENT_TARGET: "([^"]+)"', lints)), {target})

    def test_the_classes_counted_are_the_ones_the_build_names_anew(self):
        # build.rs names the bridges it compiles, and gives each class they
        # define a name of its own in the look's build.
        build = (ROOT / "build.rs").read_text()
        compiled = set(re.findall(r'"(platform/ios/\w+\.m)"', build))
        present = {str(source.relative_to(ROOT)) for source in (ROOT / "platform/ios").glob("*.m")}
        self.assertEqual(compiled, present)
        classes = look.own_classes()
        self.assertTrue(classes)
        self.assertEqual(len(classes), len(set(classes)))
        for source in sorted(present):
            self.assertNotRegex((ROOT / source).read_text(), r"(?m)^@implementation \w+\s*\(",
                                f"{source} defines a category, which has no name to change")


if __name__ == "__main__":
    unittest.main()
