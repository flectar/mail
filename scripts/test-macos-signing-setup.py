#!/usr/bin/env python3
"""Check configure-macos-signing.py with real OpenSSL files and a stand-in for gh."""

import base64
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("configure_signing", SCRIPTS / "configure-macos-signing.py")
configure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(configure)

PASSWORD = "fixture password with spaces $()"
TEAM = "AB12CD34EF"
ISSUER = "69a6de7e-0000-47e3-e053-5b8c7c11a4d1"


def run(*arguments, **environment):
    subprocess.run(arguments, check=True, capture_output=True, env={**os.environ, **environment})


@unittest.skipUnless(shutil.which("openssl"), "OpenSSL is required")
class CertificateTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        # A stand-in for Apple's chain with the same names.
        self.ca_key = self.root / "ca.key"
        self.ca = self.root / "ca.pem"
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
            "-keyout", str(self.ca_key), "-out", str(self.ca),
            "-subj", "/C=US/O=Apple Inc./OU=G2/CN=Developer ID Certification Authority")

    def identity(self, subject, days=400, ca=True, encryption=()):
        key = self.root / "leaf.key"
        request = self.root / "leaf.csr"
        leaf = self.root / "leaf.pem"
        run("openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", str(key),
            "-out", str(request), "-subj", subject)
        signer = ["-CA", str(self.ca), "-CAkey", str(self.ca_key), "-CAcreateserial"] if ca else ["-signkey", str(key)]
        run("openssl", "x509", "-req", "-in", str(request), "-out", str(leaf), "-days", str(days), *signer)
        p12 = self.root / "identity.p12"
        run("openssl", "pkcs12", "-export", "-inkey", str(key), "-in", str(leaf), "-out", str(p12),
            *encryption, "-passout", "env:FIXTURE", FIXTURE=PASSWORD)
        return p12

    def test_reads_the_team_from_a_developer_id_certificate(self):
        # OpenSSL's default encryption, and the one docs/macos-signing.md
        # names for a .p12 made without a Mac.
        for encryption in ((), ("-keypbe", "PBE-SHA1-3DES", "-certpbe", "PBE-SHA1-3DES", "-macalg", "sha1")):
            with self.subTest(encryption=encryption):
                p12 = self.identity(f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Application: Flectar ({TEAM})",
                                    encryption=encryption)
                identity = configure.check_certificate(p12, PASSWORD)
                self.assertEqual(identity["team"], TEAM)
                self.assertEqual(identity["name"], f"Developer ID Application: Flectar ({TEAM})")

    def test_rejects_other_certificates(self):
        cases = {
            "an Apple Development certificate": dict(
                subject=f"/C=US/O=Flectar/OU={TEAM}/CN=Apple Development: Someone ({TEAM})"),
            "an installer certificate": dict(
                subject=f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Installer: Flectar ({TEAM})"),
            "a self-signed certificate": dict(
                subject=f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Application: Flectar ({TEAM})", ca=False),
            "a certificate about to expire": dict(
                subject=f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Application: Flectar ({TEAM})", days=10),
            "no Team ID": dict(subject="/C=US/O=Flectar/CN=Developer ID Application: Flectar"),
        }
        for case, options in cases.items():
            with self.subTest(case):
                with self.assertRaises(ValueError):
                    configure.check_certificate(self.identity(**options), PASSWORD)

    def test_rejects_a_wrong_password(self):
        p12 = self.identity(f"/C=US/O=Flectar/OU={TEAM}/CN=Developer ID Application: Flectar ({TEAM})")
        with self.assertRaisesRegex(ValueError, "password"):
            configure.check_certificate(p12, "not the password")

    def test_checks_the_notary_key(self):
        key = self.root / "AuthKey_ABCDE12345.p8"
        run("openssl", "genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", str(key))
        configure.check_notary_key(key, "ABCDE12345", ISSUER)
        for key_id, issuer in (("abc", ISSUER), ("ABCDE12345", "not-a-uuid")):
            with self.subTest(key_id=key_id, issuer=issuer), self.assertRaises(ValueError):
                configure.check_notary_key(key, key_id, issuer)
        rsa = self.root / "AuthKey_RSA0000000.p8"
        run("openssl", "genpkey", "-algorithm", "RSA", "-out", str(rsa))
        with self.assertRaisesRegex(ValueError, "P-256"):
            configure.check_notary_key(rsa, "RSA0000000", ISSUER)


class UploadTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.certificate = self.root / "identity.p12"
        self.certificate.write_bytes(b"certificate bytes")
        self.key = self.root / "AuthKey_ABCDE12345.p8"
        self.key.write_bytes(b"key bytes")

    def upload(self, responses):
        with patch.object(configure, "github_json", side_effect=responses) as github, \
                patch.object(configure.subprocess, "run") as run_command:
            configure.upload("owner/repo", "macos-release", self.certificate, PASSWORD, TEAM,
                             self.key, "ABCDE12345", ISSUER)
        return github, run_command

    def test_new_environment_is_restricted_and_secrets_go_over_stdin(self):
        github, run_command = self.upload([
            [{"environments": [{"name": "android-release"}]}],
            {"id": 42},
            None,
            {"default_branch": "main"},
            None,
            None,
        ])
        calls = [call.args[0] for call in github.call_args_list]
        self.assertEqual(calls[2], ["--method", "PUT", "repos/owner/repo/environments/macos-release"])
        body = github.call_args_list[2].args[1]
        self.assertEqual(body["reviewers"], [{"type": "User", "id": 42}])
        self.assertEqual(body["deployment_branch_policy"], {"protected_branches": False, "custom_branch_policies": True})
        self.assertEqual([call.args[1] for call in github.call_args_list[4:]],
                         [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])

        secrets = {}
        for call in run_command.call_args_list:
            command = call.args[0]
            if command[:3] == ["gh", "secret", "set"]:
                self.assertEqual(command[4:], ["--repo", "owner/repo", "--env", "macos-release"])
                secrets[command[3]] = call.kwargs["input"]
                # No secret is ever an argument.
                self.assertFalse(any(PASSWORD in part for part in command))
        self.assertEqual(secrets, {
            "FLECTAR_MACOS_CERTIFICATE_BASE64": base64.b64encode(b"certificate bytes").decode(),
            "FLECTAR_MACOS_CERTIFICATE_PASSWORD": PASSWORD,
            "FLECTAR_MACOS_NOTARY_KEY_ID": "ABCDE12345",
            "FLECTAR_MACOS_NOTARY_ISSUER_ID": ISSUER,
            "FLECTAR_MACOS_NOTARY_KEY_BASE64": base64.b64encode(b"key bytes").decode(),
        })
        variable = run_command.call_args_list[-1].args[0]
        self.assertEqual(variable, ["gh", "variable", "set", "FLECTAR_MACOS_TEAM_ID", "--repo", "owner/repo",
                                    "--env", "macos-release", "--body", TEAM])

    def test_an_unrestricted_environment_keeps_its_reviewers_and_gets_rules(self):
        # What GitHub creates when a workflow job names a missing environment.
        github, _ = self.upload([
            [{"environments": [{"name": "macos-release", "deployment_branch_policy": None, "protection_rules": [
                {"type": "required_reviewers", "reviewers": [{"type": "Team", "reviewer": {"id": 7}}]},
            ]}]}],
            None,
            {"default_branch": "main"},
            None,
            None,
        ])
        self.assertEqual(github.call_args_list[1].args[1]["reviewers"], [{"type": "Team", "id": 7}])

    def test_a_restricted_environment_is_left_alone(self):
        github, _ = self.upload([
            [{"environments": [{"name": "macos-release",
                                "deployment_branch_policy": {"custom_branch_policies": True}}]}],
            {"branch_policies": [{"name": "main", "type": "branch"}]},
        ])
        self.assertEqual(len(github.call_args_list), 2)

    def test_files_inside_the_repository_are_refused(self):
        with self.assertRaisesRegex(ValueError, "outside the repository"):
            configure.private_file(str(SCRIPTS / "configure-macos-signing.py"))


if __name__ == "__main__":
    unittest.main()
