#!/usr/bin/env python3
"""Exercise scripts/check-ios-privacy-manifest.py on stand-in app bundles, and
check the privacy manifests the iOS app ships."""

import importlib.util
import os
import plistlib
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
CHECK = SCRIPTS / "check-ios-privacy-manifest.py"
spec = importlib.util.spec_from_file_location("check_ios_privacy_manifest", CHECK)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

# Prints the symbols listed in the file next to the binary, as `nm -u -j` would.
FAKE_NM = """#!/bin/sh
for last; do :; done
cat "$last.symbols" 2>/dev/null
"""


def manifest(*declarations):
    return plistlib.dumps({
        "NSPrivacyTracking": False,
        "NSPrivacyTrackingDomains": [],
        "NSPrivacyCollectedDataTypes": [],
        "NSPrivacyAccessedAPITypes": [
            {"NSPrivacyAccessedAPIType": category, "NSPrivacyAccessedAPITypeReasons": list(reasons)}
            for category, *reasons in declarations
        ],
    })


class PrivacyManifestCheck(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        nm = self.root / "nm"
        nm.write_text(FAKE_NM)
        nm.chmod(0o755)
        self.environment = {**os.environ, "NM": str(nm)}
        self.app = self.root / "FlectarMail.app"
        self.framework = self.app / "Frameworks/PDFium.framework"
        self.framework.mkdir(parents=True)
        (self.app / "Info.plist").write_bytes(plistlib.dumps({"CFBundleExecutable": "FlectarMail"}))
        (self.framework / "Info.plist").write_bytes(plistlib.dumps({"CFBundleExecutable": "PDFium"}))
        self.binary(self.app / "FlectarMail", ["_stat", "_statfs", "_mach_absolute_time", "_free"])
        self.binary(self.framework / "PDFium", ["_fstat"])

    def binary(self, path, symbols, strings=()):
        path.write_bytes(b"\0".join([b"binary", *(name.encode() for name in strings), b""]))
        Path(f"{path}.symbols").write_text("".join(f"{symbol}\n" for symbol in symbols))

    def run_check(self):
        return subprocess.run([sys.executable, str(CHECK), str(self.app)], env=self.environment,
                              capture_output=True, text=True)

    def write_manifests(self, app=None):
        (self.app / check.MANIFEST).write_bytes(app or manifest(
            ("NSPrivacyAccessedAPICategoryFileTimestamp", "C617.1"),
            ("NSPrivacyAccessedAPICategoryDiskSpace", "E174.1"),
            ("NSPrivacyAccessedAPICategorySystemBootTime", "35F9.1"),
        ))
        (self.framework / check.MANIFEST).write_bytes(
            manifest(("NSPrivacyAccessedAPICategoryFileTimestamp", "C617.1")))

    def test_an_app_that_declares_what_it_uses_passes(self):
        self.write_manifests()
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("declares every required reason API", result.stdout)

    def test_an_undeclared_category_names_the_api(self):
        self.write_manifests(manifest(
            ("NSPrivacyAccessedAPICategoryFileTimestamp", "C617.1"),
            ("NSPrivacyAccessedAPICategorySystemBootTime", "35F9.1"),
        ))
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("FlectarMail.app uses statfs", result.stderr)
        self.assertIn("NSPrivacyAccessedAPICategoryDiskSpace", result.stderr)

    def test_a_framework_needs_its_own_manifest_once_it_uses_an_api(self):
        self.write_manifests()
        (self.framework / check.MANIFEST).unlink()
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("PDFium.framework has no PrivacyInfo.xcprivacy", result.stderr)
        self.binary(self.framework / "PDFium", ["_free"])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_app_always_needs_a_manifest(self):
        self.write_manifests()
        (self.app / check.MANIFEST).unlink()
        self.binary(self.app / "FlectarMail", ["_free"])
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("FlectarMail.app has no PrivacyInfo.xcprivacy", result.stderr)

    def test_objective_c_names_count_as_use(self):
        self.write_manifests()
        self.binary(self.app / "FlectarMail", ["_stat", "_statfs", "_mach_absolute_time"],
                    strings=["standardUserDefaults"])
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("NSPrivacyAccessedAPICategoryUserDefaults", result.stderr)

    def test_symbol_variants_and_class_references_are_recognised(self):
        self.binary(self.app / "FlectarMail", ["_stat$INODE64", "_OBJC_CLASS_$_NSUserDefaults"])
        with unittest.mock.patch.dict(os.environ, {"NM": self.environment["NM"]}):
            symbols = check.imported_symbols(self.app / "FlectarMail")
            used = check.used_categories(self.app / "FlectarMail")
        self.assertEqual(symbols, {"stat", "OBJC_CLASS_$_NSUserDefaults"})
        self.assertEqual(set(used), {"NSPrivacyAccessedAPICategoryFileTimestamp",
                                     "NSPrivacyAccessedAPICategoryUserDefaults"})

    def test_a_reason_from_another_category_is_refused(self):
        self.write_manifests(manifest(
            ("NSPrivacyAccessedAPICategoryFileTimestamp", "C617.1"),
            ("NSPrivacyAccessedAPICategoryDiskSpace", "35F9.1"),
            ("NSPrivacyAccessedAPICategorySystemBootTime", "35F9.1"),
        ))
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("NSPrivacyAccessedAPICategoryDiskSpace reasons it does not take: 35F9.1", result.stderr)

    def test_collected_data_must_be_described_fully(self):
        self.write_manifests()
        content = plistlib.loads((self.app / check.MANIFEST).read_bytes())
        content["NSPrivacyCollectedDataTypes"] = [{
            "NSPrivacyCollectedDataType": "NSPrivacyCollectedDataTypeUserID",
            "NSPrivacyCollectedDataTypeLinked": True,
            "NSPrivacyCollectedDataTypeTracking": False,
        }]
        (self.app / check.MANIFEST).write_bytes(plistlib.dumps(content))
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("describes collected data incompletely", result.stderr)
        content["NSPrivacyCollectedDataTypes"][0].update({
            "NSPrivacyCollectedDataTypePurposes": ["NSPrivacyCollectedDataTypePurposeAppFunctionality"],
            "NSPrivacyCollectedDataTypeTracking": True,
        })
        (self.app / check.MANIFEST).write_bytes(plistlib.dumps(content))
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("for tracking but says the app doesn't track", result.stderr)

    def test_a_manifest_must_say_whether_the_app_tracks(self):
        self.write_manifests()
        content = plistlib.loads((self.app / check.MANIFEST).read_bytes())
        del content["NSPrivacyTracking"]
        (self.app / check.MANIFEST).write_bytes(plistlib.dumps(content))
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("NSPrivacyTracking", result.stderr)


class ShippedManifests(unittest.TestCase):
    def test_the_app_and_pdfium_manifests_are_valid(self):
        for path in (ROOT / "platform/ios/PrivacyInfo.xcprivacy", ROOT / "platform/ios/PDFium.xcprivacy"):
            declared, problems = check.declared_categories(path)
            self.assertEqual(problems, [], path)
            self.assertTrue(declared, path)
            content = plistlib.loads(path.read_bytes())
            self.assertIs(content["NSPrivacyTracking"], False, path)
            self.assertEqual(content["NSPrivacyTrackingDomains"], [], path)
        # What Flectar Mail Sync's server keeps readable, the random IDs of the
        # sync group and its devices, and the address somebody gives for news
        # (flectar.com/mail/privacy/, sections 7.1 and 6).
        app = plistlib.loads((ROOT / "platform/ios/PrivacyInfo.xcprivacy").read_bytes())
        self.assertEqual(
            sorted(entry["NSPrivacyCollectedDataType"] for entry in app["NSPrivacyCollectedDataTypes"]),
            [
                "NSPrivacyCollectedDataTypeDeviceID",
                "NSPrivacyCollectedDataTypeEmailAddress",
                "NSPrivacyCollectedDataTypeUserID",
            ])

    def test_the_build_installs_both_manifests(self):
        project = (ROOT / "platform/ios/project.yml").read_text()
        self.assertIn("- path: PrivacyInfo.xcprivacy\n        buildPhase: resources", project)
        build = (ROOT / "platform/ios/build-with-cargo.sh").read_text()
        self.assertIn('cp "$project_dir/platform/ios/PDFium.xcprivacy" "$framework/PrivacyInfo.xcprivacy"', build)
        package = (ROOT / "scripts/package-ios.sh").read_text()
        self.assertIn('scripts/check-ios-privacy-manifest.py" "$app"', package)


if __name__ == "__main__":
    unittest.main()
