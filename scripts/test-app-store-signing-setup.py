#!/usr/bin/env python3
"""Check configure-app-store-signing.py with OpenSSL fixtures and a stand-in for gh.

The certificate and profile tests make a throwaway authority, certificate and
profile in a temporary folder, so CI runs them; FLECTAR_SKIP_KEY_FIXTURES=1
skips them on machines that must not make keys.
"""

import base64
from datetime import datetime, timedelta, timezone
import importlib.util
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("configure_app_store", SCRIPTS / "configure-app-store-signing.py")
configure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(configure)
spec = importlib.util.spec_from_file_location("macos_setup_tests", SCRIPTS / "test-macos-signing-setup.py")
macos_tests = importlib.util.module_from_spec(spec)
spec.loader.exec_module(macos_tests)
FakeGitHub = macos_tests.FakeGitHub
protected = macos_tests.protected

PASSWORD = "fixture password with spaces $()"
TEAM = "AB12CD34EF"
ISSUER = "69a6de7e-0000-47e3-e053-5b8c7c11a4d1"
CERTIFICATE_DER = b"0\x82 the certificate"
FIXTURES = shutil.which("openssl") and os.environ.get("FLECTAR_SKIP_KEY_FIXTURES") != "1"


def run(*arguments, **environment):
    subprocess.run(arguments, check=True, capture_output=True, env={**os.environ, **environment})


def app_store_profile(**changes):
    """The parts of an App Store Connect profile the script reads."""
    content = {
        "Name": "Flectar Mail App Store",
        "UUID": "00000000-1111-2222-3333-444444444444",
        "TeamIdentifier": [TEAM],
        "Platform": ["iOS", "xrOS", "visionOS"],
        "ExpirationDate": datetime.now(timezone.utc).replace(microsecond=0) + timedelta(days=300),
        "DeveloperCertificates": [CERTIFICATE_DER],
        "Entitlements": {
            "application-identifier": f"{TEAM}.com.flectar.mail",
            "com.apple.developer.team-identifier": TEAM,
            "get-task-allow": False,
            "beta-reports-active": True,
        },
    }
    for key, value in changes.items():
        if value is None:
            content.pop(key, None)
        else:
            content[key] = value
    return content


class ProfileTests(unittest.TestCase):
    def check(self, content):
        with patch.object(configure, "profile_plist", return_value=content):
            return configure.check_profile(Path("profile.mobileprovision"), TEAM, CERTIFICATE_DER)

    def test_an_app_store_profile_for_this_app_passes(self):
        details = self.check(app_store_profile())
        self.assertEqual(details["uuid"], "00000000-1111-2222-3333-444444444444")
        self.assertEqual(details["name"], "Flectar Mail App Store")

    def test_other_profiles_are_refused(self):
        entitlements = app_store_profile()["Entitlements"]
        cases = {
            "another team": dict(TeamIdentifier=["ZZ99ZZ99ZZ"]),
            "another app": dict(Entitlements={**entitlements, "application-identifier": f"{TEAM}.com.example"}),
            "a wildcard App ID": dict(Entitlements={**entitlements, "application-identifier": f"{TEAM}.*"}),
            "a development profile": dict(ProvisionedDevices=["00008110-000000000000001E"],
                                          Entitlements={**entitlements, "get-task-allow": True}),
            "an ad hoc profile": dict(ProvisionedDevices=["00008110-000000000000001E"]),
            "an in-house profile": dict(ProvisionsAllDevices=True),
            "debugging allowed": dict(Entitlements={**entitlements, "get-task-allow": True}),
            "a macOS profile": dict(Platform=["OSX"]),
            "another certificate": dict(DeveloperCertificates=[b"0\x82 another certificate"]),
            "about to expire": dict(ExpirationDate=datetime.now(timezone.utc) + timedelta(days=10)),
            "no expiry": dict(ExpirationDate=None),
        }
        for case, changes in cases.items():
            with self.subTest(case), self.assertRaisesRegex(ValueError, "can't sign the App Store build"):
                self.check(app_store_profile(**changes))

    def test_a_profile_without_a_time_zone_is_read_as_utc(self):
        expires = (datetime.now(timezone.utc) + timedelta(days=300)).replace(tzinfo=None, microsecond=0)
        self.assertEqual(self.check(app_store_profile(ExpirationDate=expires))["expires"], f"{expires:%Y-%m-%d}")


@unittest.skipUnless(FIXTURES, "needs OpenSSL and permission to make throwaway keys")
class FixtureTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.ca_key = self.root / "ca.key"
        self.ca = self.root / "ca.pem"
        # A stand-in for Apple's intermediate with the same name.
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
            "-keyout", str(self.ca_key), "-out", str(self.ca), "-subj",
            "/CN=Apple Worldwide Developer Relations Certification Authority/OU=G3/O=Apple Inc./C=US")

    def identity(self, subject, days=400):
        key = self.root / "leaf.key"
        request = self.root / "leaf.csr"
        leaf = self.root / "leaf.pem"
        run("openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", str(key),
            "-out", str(request), "-subj", subject)
        run("openssl", "x509", "-req", "-in", str(request), "-out", str(leaf), "-days", str(days),
            "-CA", str(self.ca), "-CAkey", str(self.ca_key), "-CAcreateserial")
        p12 = self.root / "identity.p12"
        run("openssl", "pkcs12", "-export", "-inkey", str(key), "-in", str(leaf), "-out", str(p12),
            "-keypbe", "PBE-SHA1-3DES", "-certpbe", "PBE-SHA1-3DES", "-macalg", "sha1",
            "-passout", "env:FIXTURE", FIXTURE=PASSWORD)
        return p12

    def test_reads_an_apple_distribution_certificate(self):
        p12 = self.identity(f"/C=US/O=Flectar/OU={TEAM}/CN=Apple Distribution: Flectar ({TEAM})")
        identity = configure.setup.check_certificate(p12, PASSWORD, "distribution")
        self.assertEqual(identity["team"], TEAM)
        self.assertEqual(identity["name"], f"Apple Distribution: Flectar ({TEAM})")
        self.assertTrue(identity["der"].startswith(b"0\x82"))

    def test_rejects_other_certificates(self):
        for subject in (
            f"/C=US/O=Flectar/OU={TEAM}/CN=Apple Development: Someone ({TEAM})",
            f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Application: Flectar ({TEAM})",
            f"/C=US/O=Flectar/OU={TEAM}/CN=iPhone Distribution: Flectar ({TEAM})",
        ):
            with self.subTest(subject), self.assertRaises(ValueError):
                configure.setup.check_certificate(self.identity(subject), PASSWORD, "distribution")

    def test_a_developer_id_certificate_needs_its_own_authority(self):
        p12 = self.identity(f"/C=US/O=Flectar/OU={TEAM}/CN=Apple Distribution: Flectar ({TEAM})")
        with self.assertRaisesRegex(ValueError, "Developer ID"):
            configure.setup.check_certificate(p12, PASSWORD, "developer-id")

    def test_reads_the_signed_profile(self):
        # A profile is a property list in a CMS signature, as Apple's portal
        # signs it.
        content = app_store_profile()
        plist = self.root / "profile.plist"
        plist.write_bytes(plistlib.dumps(content))
        profile = self.root / "profile.mobileprovision"
        run("openssl", "cms", "-sign", "-nodetach", "-binary", "-outform", "DER", "-in", str(plist),
            "-signer", str(self.ca), "-inkey", str(self.ca_key), "-out", str(profile))
        self.assertEqual(configure.profile_plist(profile)["UUID"], content["UUID"])
        details = configure.check_profile(profile, TEAM, CERTIFICATE_DER)
        self.assertEqual(details["name"], "Flectar Mail App Store")
        broken = self.root / "broken.mobileprovision"
        broken.write_bytes(b"not a profile")
        with self.assertRaisesRegex(ValueError, "not a provisioning profile"):
            configure.profile_plist(broken)


class UploadTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.certificate = self.root / "distribution.p12"
        self.certificate.write_bytes(b"certificate bytes")
        self.profile = self.root / "app-store.mobileprovision"
        self.profile.write_bytes(b"profile bytes")
        self.key = self.root / "AuthKey_ABCDE12345.p8"
        self.key.write_bytes(b"key bytes")

    def upload(self, github):
        with patch.object(configure.setup, "github_json", side_effect=github), \
                patch.object(configure.setup.subprocess, "run") as run_command:
            try:
                configure.upload("owner/repo", "app-store-release", self.certificate, PASSWORD, TEAM,
                                 self.profile, self.key, "ABCDE12345", ISSUER)
            finally:
                self.run_command = run_command
        return run_command

    def test_a_protected_environment_gets_the_secrets_over_stdin(self):
        github = FakeGitHub(protected(), [("main", "branch"), ("v*", "tag")], name="app-store-release")
        run_command = self.upload(github)
        self.assertFalse([arguments for arguments, _ in github.calls if "--method" in arguments])
        secrets = {}
        for call in run_command.call_args_list:
            command = call.args[0]
            if command[:3] == ["gh", "secret", "set"]:
                self.assertEqual(command[4:], ["--repo", "owner/repo", "--env", "app-store-release"])
                secrets[command[3]] = call.kwargs["input"]
                self.assertFalse(any(PASSWORD in part for part in command))
        self.assertEqual(secrets, {
            "FLECTAR_APP_STORE_CERTIFICATE_BASE64": base64.b64encode(b"certificate bytes").decode(),
            "FLECTAR_APP_STORE_CERTIFICATE_PASSWORD": PASSWORD,
            "FLECTAR_APP_STORE_PROFILE_BASE64": base64.b64encode(b"profile bytes").decode(),
            "FLECTAR_APP_STORE_API_KEY_ID": "ABCDE12345",
            "FLECTAR_APP_STORE_API_ISSUER_ID": ISSUER,
            "FLECTAR_APP_STORE_API_KEY_BASE64": base64.b64encode(b"key bytes").decode(),
        })
        self.assertEqual(run_command.call_args_list[-1].args[0],
                         ["gh", "variable", "set", "FLECTAR_APP_STORE_TEAM_ID", "--repo", "owner/repo",
                          "--body", TEAM])

    def test_a_new_environment_gets_rules_but_admin_bypass_stops_the_upload(self):
        github = FakeGitHub(name="app-store-release")
        with self.assertRaisesRegex(ValueError, "Settings, Environments, app-store-release"):
            self.upload(github)
        self.assertEqual(self.run_command.call_args_list, [])
        self.assertEqual(github.policies, [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])

    def test_extra_rules_are_refused_before_any_secret(self):
        github = FakeGitHub(protected(), [("main", "branch"), ("v*", "tag"), ("ios/*", "branch")],
                            name="app-store-release")
        with self.assertRaisesRegex(ValueError, "branch ios/\\*"):
            self.upload(github)
        self.assertEqual(self.run_command.call_args_list, [])

    def test_files_inside_the_repository_are_refused(self):
        with self.assertRaisesRegex(ValueError, "outside the repository"):
            configure.setup.private_file(str(SCRIPTS / "configure-app-store-signing.py"))


if __name__ == "__main__":
    unittest.main()
