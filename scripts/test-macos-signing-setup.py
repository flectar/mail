#!/usr/bin/env python3
"""Check configure-macos-signing.py with real OpenSSL files and a stand-in for gh."""

import base64
import importlib.util
import os
from pathlib import Path
import re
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
class AuthorityTests(unittest.TestCase):
    def test_both_scripts_accept_apples_own_authorities(self):
        # Apple's published intermediates, whose subjects are the issuers of
        # the certificates they sign.
        keychain = (SCRIPTS / "macos-signing-keychain.sh").read_text()
        patterns = re.findall(r"issuer_pattern='([^']+)'", keychain)
        self.assertEqual(len(patterns), 2)
        for kind, file, count, pattern in (
            ("distribution", "ios/apple-wwdr-intermediates.pem", 4, patterns[0]),
            ("developer-id", "macos/developer-id-g2-ca.pem", 1, patterns[1]),
        ):
            certificates = re.findall(
                rb"-----BEGIN CERTIFICATE-----.+?-----END CERTIFICATE-----",
                (SCRIPTS.parent / "platform" / file).read_bytes(), re.S,
            )
            self.assertEqual(len(certificates), count)
            for certificate in certificates:
                name = configure.setup.openssl(
                    ["x509", "-noout", "-subject", "-nameopt", "RFC2253"], data=certificate,
                ).decode().split("=", 1)[1].strip()
                with self.subTest(name):
                    self.assertRegex(name, configure.setup.KINDS[kind][1])
                    self.assertRegex(name, f"^{pattern}$")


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
            "-subj", "/CN=Developer ID Certification Authority/OU=G2/O=Apple Inc./C=US")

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




class FakeGitHub:
    """The parts of GitHub's environments API the script uses, with state.

    `environment` is None until it exists. GitHub creates one with admin
    bypass on, as its settings page does.
    """

    def __init__(self, environment=None, policies=(), name="macos-release"):
        self.name = name
        self.endpoint = f"repos/owner/repo/environments/{name}"
        self.environment = environment
        self.policies = [{"name": name, "type": kind} for name, kind in policies]
        self.calls = []

    def __call__(self, arguments, body=None):
        self.calls.append((arguments, body))
        if arguments == ["repos/owner/repo/environments", "--paginate"]:
            environments = [{"name": "android-release"}]
            if self.environment is not None:
                environments.append({"name": self.name, **self.environment})
            return [{"environments": environments}]
        if arguments == ["repos/owner/repo"]:
            return {"default_branch": "main"}
        if arguments == ["user"]:
            return {"id": 42}
        if arguments == ["--method", "PUT", self.endpoint]:
            environment = self.environment or {"can_admins_bypass": True}
            policy = body["deployment_branch_policy"]
            if not policy["custom_branch_policies"]:
                self.policies = []
            self.environment = {
                **environment,
                "deployment_branch_policy": policy,
                "protection_rules": [{"type": "required_reviewers", "reviewers": [
                    {"type": reviewer["type"], "reviewer": {"id": reviewer["id"]}} for reviewer in body["reviewers"]
                ]}],
            }
            return None
        if arguments == [self.endpoint]:
            return {"name": self.name, **self.environment}
        if arguments == [f"{self.endpoint}/deployment-branch-policies", "--paginate"]:
            # GitHub answers 404 here unless custom branch policies are on.
            policy = (self.environment or {}).get("deployment_branch_policy") or {}
            if not policy.get("custom_branch_policies"):
                raise subprocess.CalledProcessError(1, ["gh", "api", *arguments])
            return [{"total_count": len(self.policies), "branch_policies": list(self.policies)}]
        if arguments == ["--method", "POST", f"{self.endpoint}/deployment-branch-policies"]:
            self.policies.append(dict(body))
            return None
        raise AssertionError(f"Unexpected gh api call: {arguments}")


def protected(reviewers=({"type": "User", "reviewer": {"id": 7}},), bypass=False, custom=True):
    return {
        "can_admins_bypass": bypass,
        "deployment_branch_policy": {"protected_branches": not custom, "custom_branch_policies": custom},
        "protection_rules": [{"type": "required_reviewers", "reviewers": list(reviewers)}] if reviewers else [],
    }


class UploadTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.certificate = self.root / "identity.p12"
        self.certificate.write_bytes(b"certificate bytes")
        self.key = self.root / "AuthKey_ABCDE12345.p8"
        self.key.write_bytes(b"key bytes")

    def upload(self, github):
        with patch.object(configure.setup, "github_json", side_effect=github), \
                patch.object(configure.subprocess, "run") as run_command:
            try:
                configure.upload("owner/repo", "macos-release", self.certificate, PASSWORD, TEAM,
                                 self.key, "ABCDE12345", ISSUER)
            finally:
                self.run_command = run_command
        return run_command

    def assert_nothing_uploaded(self):
        self.assertEqual(self.run_command.call_args_list, [])

    def test_paginated_output_is_read_page_by_page(self):
        pages = '{"environments": [{"name": "a"}]}\n{"environments": [\n {"name": "b"}]}\n'
        with patch.object(configure.subprocess, "run",
                          return_value=subprocess.CompletedProcess([], 0, stdout=pages)):
            result = configure.github_json(["repos/owner/repo/environments", "--paginate"])
        self.assertEqual([item["name"] for page in result for item in page["environments"]], ["a", "b"])

    def test_a_protected_environment_gets_the_secrets_over_stdin(self):
        github = FakeGitHub(protected(), [("main", "branch"), ("v*", "tag")])
        run_command = self.upload(github)
        # Nothing about the environment changed.
        self.assertFalse([arguments for arguments, _ in github.calls if "--method" in arguments])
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
        # A repository variable, so a release fails without the secrets.
        variable = run_command.call_args_list[-1].args[0]
        self.assertEqual(variable, ["gh", "variable", "set", "FLECTAR_MACOS_TEAM_ID", "--repo", "owner/repo",
                                    "--body", TEAM])

    def test_a_new_environment_gets_rules_but_admin_bypass_stops_the_upload(self):
        github = FakeGitHub()
        with self.assertRaisesRegex(ValueError, "Allow administrators to bypass configured protection rules"):
            self.upload(github)
        self.assert_nothing_uploaded()
        put = next(body for arguments, body in github.calls if arguments[:2] == ["--method", "PUT"])
        self.assertEqual(put["reviewers"], [{"type": "User", "id": 42}])
        self.assertEqual(put["deployment_branch_policy"], {"protected_branches": False, "custom_branch_policies": True})
        self.assertEqual(github.policies, [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])
        # Once the owner clears the setting, a second run uploads.
        github.environment["can_admins_bypass"] = False
        self.upload(github)
        self.assertEqual(len(self.run_command.call_args_list), 6)

    def test_a_restricted_environment_without_a_reviewer_gets_one(self):
        github = FakeGitHub(protected(reviewers=()), [("main", "branch"), ("v*", "tag")])
        self.upload(github)
        put = next(body for arguments, body in github.calls if arguments[:2] == ["--method", "PUT"])
        self.assertEqual(put["reviewers"], [{"type": "User", "id": 42}])
        self.assertEqual(len(self.run_command.call_args_list), 6)

    def test_an_unrestricted_environment_keeps_its_reviewers_and_gets_rules(self):
        # What GitHub creates when a workflow job names a missing environment,
        # here with a reviewer added and bypass already cleared.
        github = FakeGitHub({"can_admins_bypass": False, "deployment_branch_policy": None, "protection_rules": [
            {"type": "required_reviewers", "reviewers": [{"type": "Team", "reviewer": {"id": 7}}]},
        ]})
        self.upload(github)
        put = next(body for arguments, body in github.calls if arguments[:2] == ["--method", "PUT"])
        self.assertEqual(put["reviewers"], [{"type": "Team", "id": 7}])
        self.assertEqual(github.policies, [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])

    def test_protected_branches_mode_is_switched_to_the_two_rules(self):
        github = FakeGitHub(protected(custom=False))
        self.upload(github)
        self.assertEqual(github.environment["deployment_branch_policy"],
                         {"protected_branches": False, "custom_branch_policies": True})
        self.assertEqual(github.policies, [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])

    def test_extra_rules_are_refused_before_any_secret(self):
        github = FakeGitHub(protected(), [("main", "branch"), ("v*", "tag"), ("release/*", "branch")])
        with self.assertRaisesRegex(ValueError, "branch release/\\*"):
            self.upload(github)
        self.assert_nothing_uploaded()
        self.assertFalse([arguments for arguments, _ in github.calls if "--method" in arguments])

    def test_admin_bypass_is_refused_before_any_secret(self):
        github = FakeGitHub(protected(bypass=True), [("main", "branch"), ("v*", "tag")])
        with self.assertRaisesRegex(ValueError, "Settings, Environments, macos-release"):
            self.upload(github)
        self.assert_nothing_uploaded()

    def test_an_interrupted_first_run_is_repaired(self):
        # The first run stopped after the branch rule, before the tag rule.
        github = FakeGitHub(protected(), [("main", "branch")])
        self.upload(github)
        self.assertEqual(github.policies, [{"name": "main", "type": "branch"}, {"name": "v*", "type": "tag"}])
        self.assertEqual(len(self.run_command.call_args_list), 6)

    def test_files_inside_the_repository_are_refused(self):
        with self.assertRaisesRegex(ValueError, "outside the repository"):
            configure.private_file(str(SCRIPTS / "configure-macos-signing.py"))


if __name__ == "__main__":
    unittest.main()
