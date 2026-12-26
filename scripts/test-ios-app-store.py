#!/usr/bin/env python3
"""Check the steps of the App Store export in scripts/ios-app-store.py."""

import importlib.util
import os
from pathlib import Path
import plistlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("ios_app_store", SCRIPTS / "ios-app-store.py")
store = importlib.util.module_from_spec(spec)
spec.loader.exec_module(store)
release_spec = importlib.util.spec_from_file_location("ios_release", SCRIPTS / "ios-release.py")
ios_release = importlib.util.module_from_spec(release_spec)
release_spec.loader.exec_module(ios_release)

TEAM = "AB12CD34EF"
UUID = "00000000-1111-2222-3333-444444444444"


def version_key(build: str) -> tuple[int, ...]:
    """How App Store Connect and iOS order build strings: number by number."""
    return tuple(int(part) for part in build.split("."))


class BuildNumberTests(unittest.TestCase):
    def test_carries_the_version_code_run_and_attempt(self):
        self.assertEqual(store.build_number("0.1.0-beta.2", 1234, 1), "1001002.1234.1")
        self.assertEqual(store.build_number("0.1.0", 1300, 2), "1009999.1300.2")

    def test_numbers_only_grow(self):
        # A dispatch on main before the version bump, the tag, a re-run of
        # the tag, a later dispatch on the same version, the next prerelease,
        # and the release.
        uploads = [
            store.build_number("0.1.0-beta.1", 900, 1),
            store.build_number("0.1.0-beta.2", 1000, 1),
            store.build_number("0.1.0-beta.2", 1000, 2),
            store.build_number("0.1.0-beta.2", 1010, 1),
            store.build_number("0.1.0-beta.3", 1011, 1),
            store.build_number("0.1.0", 1100, 1),
        ]
        self.assertEqual(uploads, sorted(uploads, key=version_key))
        self.assertEqual(len(set(uploads)), len(uploads))
        # Apple reads at most three numbers.
        self.assertTrue(all(len(build.split(".")) == 3 for build in uploads))

    def test_refuses_what_it_cant_number(self):
        for arguments in (("0.1.0-preview.1", 1, 1), ("0.1.0", 0, 1), ("0.1.0", 1, 0)):
            with self.subTest(arguments), self.assertRaises(ValueError):
                store.build_number(*arguments)


class ExportOptionsTests(unittest.TestCase):
    def test_signs_by_hand_for_app_store_connect(self):
        options = store.export_options(TEAM, UUID, "upload", internal_only=False)
        self.assertEqual(options["method"], "app-store-connect")
        self.assertEqual(options["signingStyle"], "manual")
        self.assertEqual(options["signingCertificate"], "Apple Distribution")
        self.assertEqual(options["provisioningProfiles"], {"com.flectar.mail": UUID})
        self.assertEqual(options["teamID"], TEAM)
        self.assertIs(options["manageAppVersionAndBuildNumber"], False)
        self.assertIs(options["testFlightInternalTestingOnly"], False)
        self.assertEqual(sorted(options), sorted(store.OPTION_KEYS))
        # A plist xcodebuild can read.
        self.assertEqual(plistlib.loads(plistlib.dumps(options)), options)

    def test_test_uploads_stay_internal(self):
        self.assertIs(store.export_options(TEAM, UUID, "export", internal_only=True)
                      ["testFlightInternalTestingOnly"], True)

    def test_refuses_other_destinations(self):
        with self.assertRaises(ValueError):
            store.export_options(TEAM, UUID, "ad-hoc", internal_only=False)


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.archive = Path(self.directory.name) / "FlectarMail.xcarchive"
        self.app = self.archive / "Products/Applications/FlectarMail.app"
        self.app.mkdir(parents=True)
        (self.archive / "Info.plist").write_bytes(plistlib.dumps({
            "ApplicationProperties": {"CFBundleIdentifier": "com.flectar.mail", "CFBundleVersion": "1001002",
                                      "CFBundleShortVersionString": "0.1.0"},
            "ArchiveVersion": 2,
        }))
        # Xcode writes the app's Info.plist in binary form.
        (self.app / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "com.flectar.mail", "CFBundleVersion": "1001002",
            "CFBundleShortVersionString": "0.1.0", "DTXcode": "2660",
        }, fmt=plistlib.FMT_BINARY))

    def test_sets_the_build_number(self):
        store.prepare_archive(self.archive, "1001002.1234.1")
        data = (self.app / "Info.plist").read_bytes()
        self.assertTrue(data.startswith(b"bplist"))
        app = plistlib.loads(data)
        self.assertEqual(app["CFBundleVersion"], "1001002.1234.1")
        self.assertEqual(app["CFBundleShortVersionString"], "0.1.0")
        archive = plistlib.loads((self.archive / "Info.plist").read_bytes())
        self.assertEqual(archive["ApplicationProperties"]["CFBundleVersion"], "1001002.1234.1")

    def test_refuses_a_build_number_of_another_version(self):
        with self.assertRaisesRegex(ValueError, "must start with 1001002"):
            store.prepare_archive(self.archive, "1001003.1234.1")

    def test_refuses_a_build_from_an_older_xcode(self):
        info = plistlib.loads((self.app / "Info.plist").read_bytes())
        (self.app / "Info.plist").write_bytes(plistlib.dumps({**info, "DTXcode": "1640"}))
        with self.assertRaisesRegex(ValueError, "Xcode 1640"):
            store.prepare_archive(self.archive, "1001002.1234.1")

    def test_refuses_another_app(self):
        info = plistlib.loads((self.app / "Info.plist").read_bytes())
        (self.app / "Info.plist").write_bytes(plistlib.dumps({**info, "CFBundleIdentifier": "com.example"}))
        with self.assertRaisesRegex(ValueError, "com.example"):
            store.prepare_archive(self.archive, "1001002.1234.1")

    def entitlements(self, **changes):
        granted = {"application-identifier": f"{TEAM}.com.flectar.mail",
                   "com.apple.developer.team-identifier": TEAM, "get-task-allow": False,
                   "beta-reports-active": True, **changes}
        handle, name = tempfile.mkstemp(suffix=".plist", dir=self.directory.name)
        os.close(handle)
        path = Path(name)
        path.write_bytes(plistlib.dumps(granted))
        return path

    def exported(self):
        store.prepare_archive(self.archive, "1001002.1234.1")
        (self.app / "embedded.mobileprovision").write_bytes(b"CMS ... <string>" + UUID.encode() + b"</string>")
        # The notices platform/ios/project.yml copies in.
        for name in ios_release.LICENSE_FILES:
            (self.app / name).parent.mkdir(parents=True, exist_ok=True)
            (self.app / name).write_text("notice\n")
        return self.app

    def test_accepts_the_exported_app(self):
        app = self.exported()
        self.assertEqual(store.check_app(app, TEAM, "1001002.1234.1", self.entitlements(), UUID), [])

    def test_finds_what_is_wrong(self):
        app = self.exported()
        cases = {
            "debugging": (self.entitlements(**{"get-task-allow": True}), UUID, "get-task-allow"),
            "another team": (self.entitlements(**{"application-identifier": "ZZ99ZZ99ZZ.com.flectar.mail"}),
                             UUID, "App ID"),
            "another profile": (self.entitlements(), "99999999-1111-2222-3333-444444444444", "embedded profile"),
        }
        for case, (entitlements, uuid, message) in cases.items():
            with self.subTest(case):
                problems = store.check_app(app, TEAM, "1001002.1234.1", entitlements, uuid)
                self.assertTrue(any(message in problem for problem in problems), problems)
        (app / "embedded.mobileprovision").unlink()
        problems = store.check_app(app, TEAM, "1001002.1234.2", self.entitlements(), UUID)
        self.assertEqual(len(problems), 2, problems)

    def test_finds_each_missing_license_notice(self):
        app = self.exported()
        self.assertTrue(ios_release.LICENSE_FILES)
        for name in ios_release.LICENSE_FILES:
            with self.subTest(name):
                kept = (app / name).read_bytes()
                (app / name).unlink()
                try:
                    problems = store.check_app(app, TEAM, "1001002.1234.1", self.entitlements(), UUID)
                finally:
                    (app / name).write_bytes(kept)
                self.assertEqual(problems, [f"it lacks {name}"])


if __name__ == "__main__":
    unittest.main()
