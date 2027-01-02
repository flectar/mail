#!/usr/bin/env python3
"""Exercise release validation and publishing without contacting GitHub."""

import base64
import hashlib
import importlib.util
import io
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.dont_write_bytecode = True


def load_script(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release_metadata = load_script("release-metadata")
metadata = release_metadata.metadata
on_main = release_metadata.on_main
release_assets = load_script("prepare-release")
prepare = release_assets.prepare
android_signing = load_script("verify-android-signing")
verify_android_signing = android_signing.verify
android_version_code = load_script("android-version-code").version_code
android_certificates = load_script("android-certificate-identities")
linux_metadata = load_script("stage-linux-metadata")
ios_release = load_script("ios-release")
flathub = load_script("flathub-manifest")
stage_linux_metadata = linux_metadata.stage


def workspace_keys(manifest):
    """Keys of a parsed Cargo manifest still taken from a workspace."""
    found = []

    def walk(path, value):
        if isinstance(value, dict):
            if value.get("workspace") is True:
                found.append(".".join(path))
            for key, item in value.items():
                walk([*path, key], item)

    walk([], manifest)
    return found


# A git hook sets GIT_DIR and more for what it runs, and with those every git
# call here would work in the caller's repository.
for name in [name for name in os.environ if name.startswith("GIT_")]:
    del os.environ[name]


def git(root, *args):
    """Run git in a test repository, away from the user's git configuration."""
    environment = {
        **os.environ,
        "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "Test", "GIT_AUTHOR_EMAIL": "test@example.com",
        "GIT_COMMITTER_NAME": "Test", "GIT_COMMITTER_EMAIL": "test@example.com",
    }
    result = subprocess.run(
        ["git", "-C", str(root), *args], env=environment, capture_output=True, text=True, check=True,
    )
    return result.stdout.strip()


def fake_keytool_environment(root, github_env):
    """Put a stand-in keytool on PATH that exports a keystore's bytes as its
    public certificate, so no private keys live in fixtures."""
    keytool = root / "keytool"
    keytool.write_text(
        "#!/usr/bin/env python3\n"
        "import os, pathlib, sys\n"
        "if sys.argv[1] == '-list':\n"
        "    print('Keystore type: JKS')\n"
        "    sys.exit(0)\n"
        "assert sys.argv[1] in ('-exportcert', '-certreq')\n"
        "assert sys.argv[2] == '-keystore'\n"
        "assert sys.argv[4:8] == ['-alias', 'release-key', '-storepass:env', 'FLECTAR_ANDROID_KEYSTORE_PASSWORD']\n"
        "if os.environ['FLECTAR_ANDROID_KEYSTORE_PASSWORD'] != 'fixture store password': sys.exit(1)\n"
        "if sys.argv[1] == '-certreq':\n"
        "    assert sys.argv[8:] == ['-keypass:env', 'FLECTAR_ANDROID_KEY_PASSWORD']\n"
        "    sys.exit(0 if os.environ['FLECTAR_ANDROID_KEY_PASSWORD'] == 'fixture key password' else 1)\n"
        "data = pathlib.Path(sys.argv[3]).read_bytes()\n"
        "if data == b'unreadable keystore': sys.exit(1)\n"
        "sys.stdout.buffer.write(data)\n"
    )
    keytool.chmod(0o755)
    return {
        **os.environ, "PATH": f"{root}{os.pathsep}{os.environ['PATH']}",
        "RUNNER_TEMP": str(root), "GITHUB_ENV": str(github_env),
        "FLECTAR_ANDROID_KEY_ALIAS": "release-key",
        "FLECTAR_ANDROID_KEYSTORE_PASSWORD": "fixture store password",
        "FLECTAR_ANDROID_KEY_PASSWORD": "fixture key password",
    }


class ReleaseTests(unittest.TestCase):
    def test_android_ci_never_generates_a_release_key(self):
        for ci_variable in ("CI", "GITHUB_ACTIONS"):
            with self.subTest(ci_variable=ci_variable), tempfile.TemporaryDirectory() as directory:
                environment = {
                    **os.environ,
                    "CI": "", "GITHUB_ACTIONS": "", ci_variable: "true",
                    "FLECTAR_ANDROID_KEYSTORE": "",
                    "FLECTAR_ANDROID_VERSION_NAME": "0.1.0-alpha.8",
                    "XDG_DATA_HOME": directory,
                }
                result = subprocess.run(
                    ["bash", str(SCRIPTS / "build-android-test-apk.sh")],
                    env=environment, capture_output=True, text=True,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("requires FLECTAR_ANDROID_KEYSTORE", result.stderr)
                self.assertEqual(list(Path(directory).rglob("*")), [])

    def test_android_persistent_key_restore_and_pin(self):
        # Exercise the workflow's actual restore command and its verifier.
        # Stand in for keytool's public DER export; no private keys in fixtures.
        certificate = b"original public certificate"
        digest = hashlib.sha256(certificate).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "platform/android").mkdir(parents=True)
            pin = root / "platform/android/app-signing-certificate.sha256"
            pin.write_text(digest + "\n")
            for name in ("verify-android-keystore.sh", "restore-android-keystore.sh"):
                shutil.copyfile(SCRIPTS / name, root / "scripts" / name)
            output = root / "github-env"
            environment = fake_keytool_environment(root, output)
            for encoded, success, message in (
                ("", False, "FLECTAR_ANDROID_KEYSTORE_BASE64 is required"),
                ("not base64!", False, ""),
                (base64.b64encode(b"unreadable keystore").decode(), False, ""),
                (base64.b64encode(b"replacement public certificate").decode(), False, "differs from the pinned"),
                (base64.b64encode(certificate).decode(), True, digest),
            ):
                with self.subTest(encoded=encoded):
                    output.unlink(missing_ok=True)
                    result = subprocess.run(
                        ["bash", str(root / "scripts/restore-android-keystore.sh")], cwd=root,
                        env={**environment, "FLECTAR_ANDROID_KEYSTORE_BASE64": encoded},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, success, result.stderr)
                    self.assertIn(message, result.stdout + result.stderr)
                    if success:
                        keystore = Path(output.read_text().strip().split("=", 1)[1])
                        self.assertEqual(keystore.stat().st_mode & 0o777, 0o600)
                    else:
                        self.assertFalse(output.exists())
                        self.assertFalse(list(root.glob("flectar-app-signing.*.keystore")))
            output.unlink()
            result = subprocess.run(
                ["bash", str(root / "scripts/restore-android-keystore.sh")],
                env={**environment, "FLECTAR_ANDROID_KEYSTORE_BASE64": base64.b64encode(certificate).decode(),
                     "FLECTAR_ANDROID_KEY_PASSWORD": "wrong password"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(output.exists())
            self.assertEqual(list(root.glob("flectar-app-signing.*.keystore")), [keystore])
            for missing in ("FLECTAR_ANDROID_KEYSTORE_PASSWORD", "FLECTAR_ANDROID_KEY_ALIAS", "FLECTAR_ANDROID_KEY_PASSWORD"):
                with self.subTest(missing=missing):
                    result = subprocess.run(
                        ["bash", str(root / "scripts/restore-android-keystore.sh")],
                        env={**environment, "FLECTAR_ANDROID_KEYSTORE_BASE64": base64.b64encode(certificate).decode(),
                             missing: ""},
                        capture_output=True, text=True,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"requires {missing}", result.stderr)
                    self.assertFalse(output.exists())
                    self.assertEqual(list(root.glob("flectar-app-signing.*.keystore")), [keystore])
            for value in ("", "not-a-digest"):
                pin.write_text(value)
                result = subprocess.run(
                    ["bash", str(root / "scripts/verify-android-keystore.sh")],
                    env={**environment, "FLECTAR_ANDROID_KEYSTORE": str(keystore)},
                    capture_output=True, text=True,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("pinned Android app signing certificate SHA-256 is invalid", result.stderr)

    def test_android_upload_key_restore_uses_its_own_pin(self):
        # Google Play builds restore the upload key, which has a pin of its own.
        app_certificate = b"original public certificate"
        upload_certificate = b"upload public certificate"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            android = root / "platform/android"
            android.mkdir(parents=True)
            (android / "app-signing-certificate.sha256").write_text(hashlib.sha256(app_certificate).hexdigest() + "\n")
            (android / "play-upload-certificate.sha256").write_text(
                hashlib.sha256(upload_certificate).hexdigest() + "\n"
            )
            for name in ("verify-android-keystore.sh", "restore-android-keystore.sh"):
                shutil.copyfile(SCRIPTS / name, root / "scripts" / name)
            output = root / "github-env"
            environment = {**fake_keytool_environment(root, output), "FLECTAR_ANDROID_SIGNING_KEY": "upload"}
            for key, encoded, success, message in (
                ("upload", "", False, "required in the google-play environment"),
                ("upload", base64.b64encode(app_certificate).decode(), False,
                 "differs from the pinned Google Play upload identity"),
                ("other", base64.b64encode(upload_certificate).decode(), False, "Unknown Android signing key: other"),
                ("upload", base64.b64encode(upload_certificate).decode(), True,
                 hashlib.sha256(upload_certificate).hexdigest()),
            ):
                with self.subTest(key=key, encoded=encoded):
                    output.unlink(missing_ok=True)
                    result = subprocess.run(
                        ["bash", str(root / "scripts/restore-android-keystore.sh")], cwd=root,
                        env={**environment, "FLECTAR_ANDROID_SIGNING_KEY": key,
                             "FLECTAR_ANDROID_KEYSTORE_BASE64": encoded},
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode == 0, success, result.stderr)
                    self.assertIn(message, result.stdout + result.stderr)
                    if success:
                        keystore = Path(output.read_text().strip().split("=", 1)[1])
                        self.assertTrue(keystore.name.startswith("flectar-play-upload."))
                        self.assertEqual(keystore.stat().st_mode & 0o777, 0o600)
                    else:
                        self.assertFalse(output.exists())
                        self.assertFalse(list(root.glob("flectar-*.keystore")))

    def test_android_app_certificate_matches_its_pin(self):
        # Builds signed with the upload key take the app's identities from
        # this certificate, so it must be the pinned app signing key's.
        android = SCRIPTS.parent / "platform/android"
        der = android_certificates.certificate_der((android / "app-signing-certificate.pem").read_text())
        pin = (android / "app-signing-certificate.sha256").read_text().strip()
        self.assertEqual(hashlib.sha256(der).hexdigest(), pin)
        # The redirect registered in Entra for Android.
        self.assertEqual(dict(android_certificates.identities(der))["Microsoft redirect URI"],
                         "msauth://com.flectar.mail/RS9TNniFStgBaA%2FfPjtiGDV2PGQ%3D")
        upload_pin = (android / "play-upload-certificate.sha256").read_text()
        self.assertRegex(upload_pin, r"\A[0-9a-f]{64}\n\Z")
        self.assertNotEqual(upload_pin.strip(), pin)

    def test_android_version_codes_order_all_release_channels(self):
        versions = (
            "0.1.0-alpha.8", "0.1.0-alpha.999", "0.1.0-beta.1", "0.1.0-beta.999",
            "0.1.0-rc.1", "0.1.0-rc.999", "0.1.0", "0.1.1-alpha.1", "0.1.1",
            "0.2.0-alpha.1", "0.99.99", "1.0.0-alpha.1", "20.99.99",
        )
        codes = [android_version_code(version) for version in versions]
        self.assertEqual(codes, sorted(set(codes)))
        self.assertEqual(android_version_code("0.1.0-alpha.8"), 1_000_008)
        self.assertEqual(android_version_code("0.1.0"), 1_009_999)
        self.assertLessEqual(max(codes), 2_100_000_000)
        for version in ("21.0.0", "0.100.0", "0.0.100", "0.1.0-alpha.1000", "0.1.0-alpha.0",
                        "01.1.0", "0.1.0-dev.1", "0.1.0+build", "0.1.0-alpha.01"):
            with self.subTest(version=version), self.assertRaises(ValueError):
                android_version_code(version)

    def test_flatpak_pdfium_builds_the_pinned_release(self):
        module = (SCRIPTS.parent / "packaging/flatpak/pdfium.yml").read_text()
        # The Flatpaks build from source the PDFium branch that the other
        # packages download, so every package previews PDFs the same way.
        pinned = load_script("stage-pdfium")
        self.assertIn(
            "  - type: git\n    url: https://pdfium.googlesource.com/pdfium\n"
            f"    # branch {pinned.RELEASE}\n    commit: ",
            module,
        )
        self.assertIn(f"DEPS file of\n# the {pinned.RELEASE} branch", module)
        self.assertIn("install -Dm0755 out/Release/libpdfium.so /app/lib/flectar-mail/libpdfium.so", module)
        for manifest in ("packaging/flatpak/com.flectar.mail.yml", "packaging/flathub/com.flectar.mail.yml"):
            text = (SCRIPTS.parent / manifest).read_text()
            with self.subTest(manifest=manifest):
                self.assertIn("\nmodules:\n  # PDFium built from source; the app checks the PDF preview against it below.\n  - pdfium.yml\n", text)
                self.assertIn("      - python3 scripts/test-pdf-preview.py /app/bin/flectar-mail\n", text)

    def test_flathub_manifest_follows_the_bundle(self):
        bundle = (SCRIPTS.parent / "packaging/flatpak/com.flectar.mail.yml").read_text()
        template = flathub.TEMPLATE.read_text()
        # Permissions, runtime and cleanup must not drift between the two.
        # Only the bundle may reach the keyring, to move older credentials.
        keyring = (
            "  # Versions before the Secret portal kept credentials in the keyring. This\n"
            "  # bundle can still reach it, so they move into the sealed file as they are\n"
            "  # used. Flathub's build leaves it out.\n"
            "  - --talk-name=org.freedesktop.secrets\n"
        )
        self.assertIn(keyring, bundle)
        self.assertNotIn("org.freedesktop.secrets", template)
        self.assertEqual(
            template.split("\nmodules:\n")[0],
            bundle.split("\nmodules:\n")[0].replace(keyring, ""),
        )

        def commands(text):
            block = text.split("    build-commands:\n")[1].split("    sources:\n")[0]
            return [line for line in block.splitlines() if line.startswith("      - ")]

        def environment(text):
            names = set()
            for line in text.split("      env:\n")[1].splitlines():
                if not line.startswith("        "):
                    return names
                if not line.lstrip().startswith("#"):
                    names.add(line.split(":")[0].strip())

        # Both build the same modules the same way, PDFium included; Flathub
        # only leaves out the GitHub update check and the sign-in registrations
        # that the release job passes to the bundle.
        def modules(text):
            return [line for line in text.split("\nmodules:\n")[1].splitlines() if line.startswith("  - ")]

        self.assertEqual(modules(template), ["  - pdfium.yml", "  - name: flectar-mail"])
        self.assertEqual(modules(template), modules(bundle))
        self.assertEqual(commands(template), commands(bundle))
        self.assertEqual(environment(template), environment(bundle) - {"FLECTAR_UPDATE_CHECKS"})
        # Flathub accepts only software built from source.
        pdfium = flathub.PDFIUM_MODULE.read_text()
        self.assertNotIn("type: archive", pdfium + bundle + template)
        self.assertNotIn("pdfium-binaries", pdfium + bundle + template)
        # Every file the module lists from beside it ships with the manifest.
        local_files = re.findall(r"^    path: (\S+)$", pdfium, re.MULTILINE)
        self.assertEqual(local_files, [path.name for path in flathub.PDFIUM_FILES])
        self.assertNotIn("format=TEXT", pdfium)

        commit = "0123456789abcdef0123456789abcdef01234567"
        release = flathub.manifest(tag="v0.1.0-beta.1", commit=commit)
        self.assertIn("        tag: 'v0.1.0-beta.1'\n        commit: '0123456789abcdef0123456789abcdef01234567'\n", release)
        self.assertNotIn("@", release)
        for tag, sha in (("0.1.0", commit), ("v0.1.0-beta", commit), ("v0.1.0", "abc123"), (None, commit)):
            with self.subTest(tag=tag, commit=sha), self.assertRaises(ValueError):
                flathub.manifest(tag=tag, commit=sha)
        # Flathub's sandboxed builder only reads sources below the manifest.
        local = flathub.manifest(local=True)
        self.assertIn("      - type: dir\n        path: .\n        skip:\n          - .artifacts\n", local)
        self.assertIn("          - .flathub-local.yml\n      - packaging/flatpak/cargo-sources.json\n", local)
        self.assertIn("\nmodules:\n  # PDFium built from source; the app checks the PDF preview against it below.\n  - packaging/flatpak/pdfium.yml\n", local)
        self.assertNotIn("type: git", local)
        self.assertEqual(flathub.LOCAL_MANIFEST.parent, SCRIPTS.parent)
        with tempfile.TemporaryDirectory() as directory:
            flathub.write(Path(directory), tag="v0.1.0", commit=commit)
            for name in ("cargo-sources.json", "pdfium.yml", "generate_shim_headers.py"):
                self.assertEqual(
                    (Path(directory) / name).read_bytes(),
                    (SCRIPTS.parent / "packaging/flatpak" / name).read_bytes(),
                )

    def test_flatpak_bundle_takes_the_desktop_sign_in_registrations(self):
        # flatpak-builder runs the build in a sandbox that sees only the host
        # variables the manifest names, so the bundle must name every
        # registration the core bundles, and its release job must provide each.
        build_rs = (SCRIPTS.parent / "crates/flectar-mail-core/build.rs").read_text()
        names = re.findall(r'"(FLECTAR_\w+)"', build_rs.split("const DESKTOP_OAUTH_ENV")[1].split("];")[0])
        self.assertIn("FLECTAR_MICROSOFT_DESKTOP_CLIENT_ID", names)
        bundle = (SCRIPTS.parent / "packaging/flatpak/com.flectar.mail.yml").read_text()
        passed = bundle.split("      secret-env:\n")[1].split("    build-commands:\n")[0]
        self.assertEqual(
            re.findall(r"^        - (\S+)$", passed, re.MULTILINE), [*names, "FLECTAR_MAIL_COMMIT"]
        )
        workflow = (SCRIPTS.parent / ".github/workflows/native-platforms.yml").read_text()
        job = workflow.split("\n  flatpak:\n")[1].split("\n  flathub:\n")[0]
        checked = job.split("for name in ")[1].split("; do\n")[0].split()
        self.assertEqual(checked, names)
        for name in names:
            with self.subTest(name=name):
                # Once for the build and once for the check that it reached
                # the binary.
                self.assertEqual(job.count(f"{name}: ${{{{ secrets.{name} }}}}"), 2)

    def test_packages_built_without_git_are_given_their_commit(self):
        # Settings → About shows it (build.rs). The RPM's container can't read
        # the checkout with git, and the Flatpak's sources leave .git out.
        project = SCRIPTS.parent
        workflow = (project / ".github/workflows/native-platforms.yml").read_text()
        step = workflow.split("      - name: Build Fedora release executable\n")[1].split("      - name: ")[0]
        self.assertIn("          FLECTAR_MAIL_COMMIT: ${{ github.sha }}\n", step)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "tools").mkdir()
            shutil.copy2(SCRIPTS / "build-flatpak.sh", root / "scripts")
            for name, body in {
                "flatpak-builder": 'printf "%s" "${FLECTAR_MAIL_COMMIT-unset}" > "$COMMIT_SEEN"',
                "flatpak": 'printf bundle > "$BUNDLE"',
                "git": "echo 0123456789abcdef",
            }.items():
                tool = root / "tools" / name
                tool.write_text(f"#!/bin/sh\n{body}\n")
                tool.chmod(0o755)
            environment = {
                **os.environ, "PATH": f"{root / 'tools'}:{os.environ['PATH']}",
                "COMMIT_SEEN": str(root / "seen"),
                "BUNDLE": str(root / "target/flatpak/flectar-mail.flatpak"),
            }
            environment.pop("SOURCE_DATE_EPOCH", None)
            for given, checkout, expected in (
                ("", False, ""), ("", True, "0123456789abcdef"), ("fedcba98", True, "fedcba98"),
            ):
                with self.subTest(given=given, checkout=checkout):
                    if checkout:
                        (root / ".git").touch()
                    result = subprocess.run(
                        ["bash", "scripts/build-flatpak.sh"], cwd=root,
                        env={**environment, "FLECTAR_MAIL_COMMIT": given}, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual((root / "seen").read_text(), expected)

    def test_flatpak_cargo_sources_match_lockfile(self):
        project = SCRIPTS.parent
        packages = tomllib.loads((project / "Cargo.lock").read_text())["package"]
        expected = {
            f"cargo/vendor/{package['name']}-{package['version']}": package
            for package in packages
            if package.get("source", "").startswith("registry+")
        }
        # Git dependencies: one checkout per repository and commit, each of
        # its crates copied into the vendor directory under its name.
        git_packages = {
            f"cargo/vendor/{package['name']}": package
            for package in packages
            if package.get("source", "").startswith("git+")
        }
        repositories = {}
        for package in git_packages.values():
            source = package["source"].removeprefix("git+")
            url, _, commit = source.partition("#")
            repository, _, query = url.partition("?")
            repositories[(repository, commit)] = query
        sources = json.loads(
            (project / "packaging/flatpak/cargo-sources.json").read_text()
        )
        self.assertEqual(
            len(sources),
            len(expected) * 2 + len(repositories) + len(git_packages) * 3 + 1,
        )

        archives = {source["dest"]: source for source in sources if source["type"] == "archive"}
        checksums = {
            source["dest"]: json.loads(source["contents"])["package"]
            for source in sources
            if source["type"] == "inline" and source.get("dest-filename") == ".cargo-checksum.json"
        }
        self.assertEqual(set(archives), set(expected))
        self.assertEqual(
            checksums,
            {destination: package["checksum"] for destination, package in expected.items()}
            | {destination: None for destination in git_packages},
        )
        for destination, package in expected.items():
            name = package["name"]
            version = package["version"]
            source = archives[destination]
            self.assertEqual(source["archive-type"], "tar-gzip")
            self.assertEqual(source["sha256"], package["checksum"])
            self.assertEqual(
                source["url"],
                f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            )

        checkouts = {
            (source["url"], source["commit"]): source["dest"]
            for source in sources
            if source["type"] == "git"
        }
        self.assertEqual(set(checkouts), set(repositories))
        for (repository, commit), destination in checkouts.items():
            name = repository.rstrip("/").rsplit("/", 1)[-1]
            self.assertEqual(destination, f"flatpak-cargo/git/{name}-{commit[:7]}")
        copies = [
            command
            for source in sources
            if source["type"] == "shell"
            for command in source["commands"]
        ]
        self.assertEqual(
            sorted(command.rsplit(" ", 1)[-1].strip('"') for command in copies),
            sorted(git_packages),
        )
        manifests = {
            source["dest"]: tomllib.loads(source["contents"])
            for source in sources
            if source["type"] == "inline" and source.get("dest-filename") == "Cargo.toml"
        }
        self.assertEqual(set(manifests), set(git_packages))
        for destination, package in git_packages.items():
            # Written out without workspace settings, which the copied crate
            # can no longer reach.
            self.assertEqual(manifests[destination]["package"]["name"], package["name"])
            self.assertEqual(manifests[destination]["package"]["version"], package["version"])
            self.assertEqual(workspace_keys(manifests[destination]), [])

        config = (
            '[source.vendored-sources]\n'
            'directory = "cargo/vendor"\n\n'
            '[source.crates-io]\n'
            'replace-with = "vendored-sources"\n'
        )
        for (repository, commit), query in sorted(repositories.items()):
            key, _, value = query.partition("=")
            config += (
                f'\n[source."{repository}"]\n'
                f'git = "{repository}"\n'
                'replace-with = "vendored-sources"\n'
                f'{key} = "{value}"\n'
            )
        self.assertEqual(
            sources[-1],
            {
                "type": "inline",
                "contents": config,
                "dest": "cargo",
                "dest-filename": "config",
            },
        )

    def test_android_ci_output_and_oauth_fingerprints(self):
        signing = (SCRIPTS / "fixtures/apksigner-v2.txt").read_text()
        expected = "6f269ab047ca5d5eae7317758a265251e3d5645c5307633a5b92d192b8646280"
        for output in (signing, signing.replace("V2 Signer:", "Signer #1")):
            verify_android_signing(output, "test", expected)
            verify_android_signing(output, "production", expected)
            with self.assertRaises(ValueError):
                verify_android_signing(output, "test", "00" * 32)
            with self.assertRaises(ValueError):
                verify_android_signing(output, "production")
            self.assertEqual(android_signing.certificate_digest(output, "SHA-1"), "ce48c46e4aa046ef007c1f965f8797691ba40e9f")
        with self.assertRaisesRegex(ValueError, "unsupported output format"):
            verify_android_signing(signing.replace("V2 Signer:", "Unknown Signer:"), "test", expected)

        # The subsequent OAuth identity-export step must support the same SDK
        # format as APK verification, or a valid package would still fail CI.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            build_tools = root / "build-tools/36.0.0"
            build_tools.mkdir(parents=True)
            signer = build_tools / "apksigner"
            signer.write_text(f"#!/usr/bin/env python3\nprint({signing!r})\n")
            signer.chmod(0o755)
            apk = root / "app.apk"
            apk.write_bytes(b"fixture")
            output = subprocess.check_output(
                ["bash", str(SCRIPTS / "android-signing-identities.sh"), str(apk)],
                env={**os.environ, "ANDROID_HOME": str(root)}, text=True,
            )
            self.assertIn("Google Android OAuth SHA-1: CE:48:C4:6E:4A:A0:46:EF:00:7C:1F:96:5F:87:97:69:1B:A4:0E:9F", output)
            self.assertIn("Microsoft redirect URI: msauth://com.flectar.mail/", output)

    def test_android_signing_uses_certificate_not_display_name(self):
        digest = "ab" * 32
        for subject in ("CN=Flectar Mail Test, O=Android, C=US", "C=US,O=Android,CN=Flectar Mail Test"):
            signing = (
                "Verified using v2 scheme (APK Signature Scheme v2): true\n"
                "Number of signers: 1\n"
                f"Signer #1 certificate DN: {subject}\n"
                f"Signer #1 certificate SHA-256 digest: {digest}\n"
            )
            for mode in ("test", "production"):
                with self.subTest(subject=subject, mode=mode):
                    verify_android_signing(signing, mode, digest.upper())
                    for expected in (None, "", "invalid", "cd" * 32):
                        with self.assertRaises(ValueError):
                            verify_android_signing(signing, mode, expected)
                    with self.assertRaises(ValueError):
                        verify_android_signing(signing.replace("signers: 1", "signers: 2"), mode, digest)
                    with self.assertRaises(ValueError):
                        verify_android_signing(signing.replace(": true", ": false"), mode, digest)
        # A plausible release subject cannot make a replacement key trusted.
        production = signing.replace("CN=Flectar Mail Test", "CN=Flectar").replace(digest, "cd" * 32)
        with self.assertRaises(ValueError):
            verify_android_signing(production, "production", digest)

    def test_linux_metadata_versions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "resources").mkdir()
            for name in ("com.flectar.mail.desktop", "com.flectar.mail.metainfo.xml"):
                shutil.copyfile(SCRIPTS.parent / "resources" / name, root / "resources" / name)
            for version in ("0.2.0-alpha.1", "0.2.0-beta.2", "0.2.0-rc.3", "0.2.0"):
                with self.subTest(version=version):
                    (root / "Cargo.toml").write_text(f'[package]\nversion = "{version}"\n')
                    destination = root / version
                    with patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767225600"}):
                        stage_linux_metadata(root, destination, arch="aarch64")
                    desktop = (destination / "usr/share/applications/com.flectar.mail.desktop").read_text()
                    self.assertIn(f"X-AppImage-Version={version}\n", desktop)
                    self.assertIn("X-AppImage-Arch=aarch64\n", desktop)
                    release = ET.parse(destination / "usr/share/metainfo/com.flectar.mail.metainfo.xml").find("./releases/release")
                    self.assertEqual(release.get("version"), version)
                    self.assertEqual(release.get("date"), "2026-01-01")
                    self.assertEqual(release.get("type"), "development" if "-" in version else "stable")
                    # Repackaging the same source must produce identical metadata
                    # without consulting the current date.
                    repeated = root / f"{version}-repeated"
                    with patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767225600"}):
                        with patch.object(linux_metadata, "datetime", wraps=linux_metadata.datetime) as clock:
                            clock.now.side_effect = AssertionError("Metadata must use the source date")
                            stage_linux_metadata(root, repeated, arch="aarch64")
                    for path in destination.rglob("*"):
                        if path.is_file():
                            self.assertEqual(path.read_bytes(), (repeated / path.relative_to(destination)).read_bytes())
                    # A rebuild of the current release keeps its listed date,
                    # and the history keeps every published release.
                    releases = ET.parse(destination / "usr/share/metainfo/com.flectar.mail.metainfo.xml").findall("./releases/release")
                    self.assertEqual(
                        [r.get("version") for r in releases[1:]],
                        [r.get("version") for r in ET.parse(SCRIPTS.parent / "resources/com.flectar.mail.metainfo.xml").findall("./releases/release")],
                    )
                flatpak = root / f"{version}-flatpak"
                with patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767225600"}):
                    stage_linux_metadata(root, flatpak, flatpak=True)
                desktop = (flatpak / "usr/share/applications/com.flectar.mail.desktop").read_text()
                self.assertNotIn("X-AppImage-", desktop)
            listed = ET.parse(root / "resources/com.flectar.mail.metainfo.xml").find("./releases/release")
            (root / "Cargo.toml").write_text(f'[package]\nversion = "{listed.get("version")}"\n')
            with patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767225600"}):
                stage_linux_metadata(root, root / "listed", arch="x86_64")
            releases = ET.parse(root / "listed/usr/share/metainfo/com.flectar.mail.metainfo.xml").findall("./releases/release")
            self.assertEqual(releases[0].get("version"), listed.get("version"))
            self.assertEqual(releases[0].get("date"), listed.get("date"))
            self.assertEqual(len([r for r in releases if r.get("version") == listed.get("version")]), 1)
            # Every other package names the architecture it was built for.
            for arch in (None, "amd64", "arm64"):
                with self.subTest(arch=arch), self.assertRaisesRegex(ValueError, "architecture"):
                    stage_linux_metadata(root, root / "unnamed", arch=arch)
            for name in ("com.flectar.mail.desktop", "com.flectar.mail.metainfo.xml"):
                self.assertEqual((root / "resources" / name).read_bytes(), (SCRIPTS.parent / "resources" / name).read_bytes())

    def test_appimage_integration_keeps_mail_link_arguments(self):
        # The desktop entry receives mail links through %U and its New email
        # action passes an empty one; integration only replaces the program.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            appdir = root / "Flectar Mail.AppDir"
            stage_linux_metadata(SCRIPTS.parent, appdir, arch="x86_64")
            for icon in (
                "usr/share/icons/hicolor/512x512/apps/com.flectar.mail.png",
                "usr/share/icons/hicolor/scalable/apps/com.flectar.mail.svg",
            ):
                (appdir / icon).parent.mkdir(parents=True, exist_ok=True)
                (appdir / icon).write_text("icon")
            shutil.copyfile(SCRIPTS.parent / "resources/AppRun", appdir / "AppRun")
            appimage = root / "downloads/Flectar Mail.AppImage"
            appimage.parent.mkdir()
            appimage.write_text("appimage")
            home = root / "home"
            result = subprocess.run(
                ["bash", str(appdir / "AppRun"), "--integrate"],
                env={"PATH": os.environ["PATH"], "HOME": str(home), "APPIMAGE": str(appimage)},
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            installed = home / "Applications/flectar-mail.AppImage"
            desktop = (home / ".local/share/applications/com.flectar.mail.desktop").read_text()
            exec_lines = [line for line in desktop.splitlines() if line.startswith("Exec=")]
            self.assertEqual(exec_lines, [f'Exec="{installed}" %U', f'Exec="{installed}" mailto:'])
            self.assertIn("MimeType=x-scheme-handler/mailto;x-scheme-handler/mid;\n", desktop)

    def test_windows_notifications_use_the_identity_the_app_knows(self):
        # Clicks on toasts reach the app through the COM class each kind of
        # copy registers, started with the argument the app recognizes, and
        # the installed copy's Start menu shortcut names its app id.
        root = SCRIPTS.parent
        source = (root / "src/notifications/windows.rs").read_text()

        def constant(name):
            return re.search(rf'const {name}: &str = "([^"]+)"', source).group(1)

        def class_id(name):
            digits = re.search(rf"const {name}: GUID = GUID::from_u128\(0x([0-9A-F_]+)\)", source)
            return digits.group(1).replace("_", "-")

        argument = constant("ACTIVATION_ARGUMENT")
        installed = class_id("INSTALLED_ACTIVATOR")
        installer = (root / "platform/windows/installer.iss").read_text()
        shortcut = next(line for line in installer.splitlines() if line.startswith('Name: "{userprograms}'))
        self.assertIn(f'AppUserModelID: "{constant("INSTALLED_AUMID")}"', shortcut)
        self.assertIn(f'AppUserModelToastActivatorCLSID: "{installed}"', shortcut)
        self.assertIn(
            rf'Subkey: "Software\Classes\CLSID\{{{{{installed}}}\LocalServer32"; ValueType: string; '
            rf'ValueName: ""; ValueData: """{{app}}\flectar-mail.exe"" {argument}"',
            installer,
        )
        # The app registers its app id at every start and writes the picture
        # its notifications show, so uninstalling removes both.
        key = re.search(r'format!\(r"([^"{]+)\{aumid\}"\)', source).group(1)
        self.assertIn(
            f'Root: HKCU; Subkey: "{key}{constant("INSTALLED_AUMID")}"; Flags: dontcreatekey uninsdeletekey\n',
            installer,
        )
        folder, picture = re.search(
            r'var_os\("LOCALAPPDATA"\)\?\)\.join\("([^"]+)"\);\s*Some\(directory\.join\(format!\("([^"]+)"\)\)\)', source,
        ).groups()
        picture = picture.replace("{aumid}", constant("INSTALLED_AUMID"))
        self.assertIn(
            f'[UninstallDelete]\nType: files; Name: "{{localappdata}}\\{folder}\\{picture}"\n', installer,
        )
        # The app writes the menu of its taskbar button too, which Microsoft
        # has uninstallers remove.
        self.assertIn(f"DeleteList('{constant('INSTALLED_AUMID')}')", installer)
        manifest = ET.parse(root / "platform/windows/msix/AppxManifest.xml.in").getroot()
        com = "{http://schemas.microsoft.com/appx/manifest/com/windows10}"
        desktop = "{http://schemas.microsoft.com/appx/manifest/desktop/windows10}"
        server = manifest.find(f".//{com}ExeServer")
        activation = manifest.find(f".//{desktop}ToastNotificationActivation")
        self.assertEqual(server.get("Arguments"), argument)
        self.assertEqual(server.find(f"{com}Class").get("Id"), class_id("PACKAGED_ACTIVATOR"))
        self.assertEqual(activation.get("ToastActivatorCLSID"), class_id("PACKAGED_ACTIVATOR"))
        self.assertNotEqual(class_id("PACKAGED_ACTIVATOR"), installed)
        self.assertNotEqual(class_id("PORTABLE_ACTIVATOR"), installed)

    def test_windows_installer_registers_the_mail_link_handler_the_app_knows(self):
        # The installer registers the installed copy; the app finds that
        # registration, opens its Default apps page and writes the same
        # layout for a portable copy.
        root = SCRIPTS.parent
        installer = (root / "platform/windows/installer.iss").read_text()
        windows = (root / "src/default_email_app/windows.rs").read_text()
        option = re.search(
            r'MAILTO_OPTION: &str = "([^"]+)"', (root / "src/mailto_links.rs").read_text(),
        ).group(1)
        name, prog_id = re.search(
            r'const INSTALLED: Registration = Registration \{\s*name: "([^"]+)",\s*prog_id: "([^"]+)"',
            windows,
        ).groups()
        description = re.search(r'const DESCRIPTION: &str = "([^"]+)"', windows).group(1)
        self.assertIn("\nChangesAssociations=yes\n", installer)
        entries = {}
        for line in installer.splitlines():
            if not line.startswith("Root: HKA;"):
                continue
            fields = dict(
                re.match(r'\s*(\w+): (?:"((?:[^"]|"")*)"|(\S+))', field).group(1, 2)
                for field in line.split(";")[1:] if field.strip()
            )
            if "ValueName" in fields:
                entries[(fields["Subkey"], fields["ValueName"])] = fields["ValueData"]
        capabilities = rf"Software\Clients\Mail\{name}\Capabilities"
        self.assertEqual(entries[(rf"Software\RegisteredApplications", name)], capabilities)
        self.assertEqual(entries[(capabilities, "ApplicationName")], name)
        # Windows asks which app opens a link by the program's own name.
        self.assertIn(f'.set("FileDescription", "{name}")', (root / "build.rs").read_text())
        self.assertEqual(entries[(capabilities, "ApplicationDescription")], description)
        for scheme in ("mailto", "mid"):
            self.assertEqual(entries[(rf"{capabilities}\URLAssociations", scheme)], prog_id)
        # Without this key Windows says that no app opens the link.
        self.assertEqual(entries[(r"Software\Classes\mid", "URL Protocol")], "")
        self.assertIn('const URL_PROTOCOL: &str = "URL Protocol";', windows)
        self.assertIn(r'set_value(r"Software\Classes\mid", None, OsStr::new("URL:mid"))', windows)
        self.assertEqual(
            entries[(rf"Software\Classes\{prog_id}\shell\open\command", "")],
            rf'""{{app}}\flectar-mail.exe"" {option} ""%1""',
        )

    def test_linux_package_metadata(self):
        # Exercise the actual shell packagers and dpkg with a tiny existing ELF,
        # so shell expansion bugs cannot hide behind Python-only asset tests.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            paths = (
                "scripts/build-deb.sh", "scripts/build-appimage.sh",
                "scripts/stage-linux-metadata.py", "resources/AppRun",
                "LICENSE", "THIRD_PARTY_NOTICES.md",
                "resources/com.flectar.mail.desktop", "resources/com.flectar.mail.metainfo.xml",
                "resources/app-icon/flectar-mail-masked-512.png",
                "resources/app-icon/flectar-mail-masked.svg",
                "resources/fonts/google-sans-flex/OFL.txt",
                "resources/fonts/google-sans-flex/README.md",
                "resources/debian/source-control.in", "resources/debian/control.in",
            )
            for name in paths:
                destination = root / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(SCRIPTS.parent / name, destination)
            shutil.copytree(SCRIPTS.parent / "LICENSES", root / "LICENSES")
            (root / "Cargo.toml").write_text('[package]\nversion = "0.1.0-alpha.1"\n')
            (root / "target/release").mkdir(parents=True)
            shutil.copyfile("/bin/true", root / "target/release/flectar-mail")
            # This test checks package metadata using fixture ELFs. Stub only
            # the download/renderer helpers in the disposable checkout; actual
            # native PDF rendering is exercised by the dedicated smoke tests.
            (root / "scripts/stage-pdfium.py").write_text(
                "import pathlib, shutil, sys\n"
                "with open('pdfium-targets.txt', 'a') as output:\n"
                "    output.write(sys.argv[1] + '\\n')\n"
                "destination = pathlib.Path(sys.argv[2])\n"
                "destination.mkdir(parents=True, exist_ok=True)\n"
                "shutil.copyfile('/bin/true', destination / 'libpdfium.so')\n"
            )
            (root / "scripts/test-pdf-preview.py").write_text(
                "import pathlib, sys\n"
                "assert pathlib.Path(sys.argv[1]).is_file()\n"
            )
            # The host's /bin/true stands in for each architecture's executable;
            # test-pdf-packaging.py covers the real ELF helper.
            (root / "scripts/linux-elf.py").write_text(
                "import json, pathlib, sys\n"
                "with open('linux-elf-calls.jsonl', 'a') as output:\n"
                "    output.write(json.dumps(sys.argv[1:]) + '\\n')\n"
                "if sys.argv[1] == 'arch':\n"
                "    print(pathlib.Path('fixture-architecture').read_text())\n"
            )
            (root / "bin").mkdir()
            cargo = root / "bin/cargo"
            cargo.write_text(
                "#!/usr/bin/env python3\n"
                "import json, pathlib, sys\n"
                "with pathlib.Path('cargo-args.jsonl').open('a') as output:\n"
                "    output.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            )
            cargo.chmod(0o755)
            # Model the explicitly bundled X11 libraries without depending on
            # the host's development packages or invoking real deployment tools.
            libraries = root / "fixture-libs"
            libraries.mkdir()
            for name in ("libxkbcommon-x11.so.0", "libxkbcommon.so.0"):
                shutil.copyfile("/bin/true", libraries / name)
            pkg_config = root / "bin/pkg-config"
            pkg_config.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "assert sys.argv[1:] == ['--variable=libdir', 'xkbcommon-x11']\n"
                f"print({str(libraries)!r})\n"
            )
            pkg_config.chmod(0o755)
            # The fixture ELFs carry no RUNPATH; report the one linuxdeploy sets.
            readelf = root / "bin/readelf"
            readelf.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "assert sys.argv[1] == '-d'\n"
                "runpath = '$ORIGIN/../lib' if sys.argv[2].endswith('/usr/bin/flectar-mail') else '$ORIGIN'\n"
                "print(f' 0x000000000000001d (RUNPATH)            Library runpath: [{runpath}]')\n"
            )
            readelf.chmod(0o755)
            environment = {
                **os.environ, "PATH": f"{root / 'bin'}:{os.environ['PATH']}", "VERSION": "stale",
                "FLECTAR_SKIP_BUILD": "0", "FLECTAR_APP_FEATURES": "",
            }
            # These name local AppImage tools; the test sets them itself.
            for name in ("LINUXDEPLOY", "PATCHELF", "APPIMAGETOOL", "APPIMAGE_RUNTIME"):
                environment.pop(name, None)
            # A stand-in patchelf release, which a stand-in curl serves, and
            # which this copy of the packager pins instead of the real one.
            patchelf_release = root / "patchelf-release.tar.gz"
            patchelf_binary = root / "patchelf-binary"
            patchelf_binary.write_text("#!/bin/sh\necho patchelf stand-in\n")
            patchelf_binary.chmod(0o755)
            with tarfile.open(patchelf_release, "w:gz") as archive:
                archive.add(patchelf_binary, arcname="./bin/patchelf")
            packager = root / "scripts/build-appimage.sh"
            pinned, count = re.subn(
                r"(?m)^(\s*patchelf_sha256=)[0-9a-f]{64}$",
                rf"\g<1>{hashlib.sha256(patchelf_release.read_bytes()).hexdigest()}",
                packager.read_text(),
            )
            self.assertEqual(count, 2)
            packager.write_text(pinned)
            urls = root / "curl-urls.txt"
            curl = root / "bin/curl"
            curl.write_text(
                "#!/usr/bin/env python3\n"
                "import os, pathlib, shutil, sys\n"
                "arguments = sys.argv[1:]\n"
                "url = next(a for a in arguments if a.startswith('https://'))\n"
                f"with open({str(urls)!r}, 'a') as log:\n"
                "    log.write(url + '\\n')\n"
                "output = pathlib.Path(arguments[arguments.index('--output') + 1])\n"
                "if '/NixOS/patchelf/' in url and not os.environ.get('CURL_SERVES_JUNK'):\n"
                f"    shutil.copyfile({str(patchelf_release)!r}, output)\n"
                "else:\n"
                "    output.write_bytes(b'not the pinned file')\n"
            )
            curl.chmod(0o755)
            for machine, debian, pdfium in (
                ("x86_64", "amd64", "linux-x64"), ("aarch64", "arm64", "linux-arm64"),
            ):
                with self.subTest(machine=machine):
                    (root / "fixture-architecture").write_text(f"{machine} {debian} {pdfium}")
                    for name in ("pdfium-targets.txt", "linux-elf-calls.jsonl"):
                        (root / name).unlink(missing_ok=True)
                    result = subprocess.run(
                        ["bash", str(root / "scripts/build-deb.sh")], cwd=root,
                        env=environment, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    package = root / f"target/deb/flectar-mail_0.1.0~alpha.1_{debian}.deb"
                    self.assertTrue(package.is_file())
                    self.assertIn(b"data.tar.xz", package.read_bytes())
                    for field, expected in (("Version", "0.1.0~alpha.1"), ("Architecture", debian)):
                        value = subprocess.check_output(["dpkg-deb", "--field", str(package), field], text=True)
                        self.assertEqual(value.strip(), expected)
                    extracted = root / f"extracted-{machine}"
                    subprocess.run(["dpkg-deb", "--extract", str(package), str(extracted)], check=True)
                    desktop_path = "usr/share/applications/com.flectar.mail.desktop"
                    metainfo_path = "usr/share/metainfo/com.flectar.mail.metainfo.xml"
                    desktop = (extracted / desktop_path).read_text()
                    self.assertIn("X-AppImage-Version=0.1.0-alpha.1\n", desktop)
                    self.assertIn(f"X-AppImage-Arch={machine}\n", desktop)
                    release = ET.parse(extracted / metainfo_path).find("./releases/release")
                    self.assertEqual(release.get("version"), "0.1.0-alpha.1")
                    self.assertEqual(release.get("type"), "development")

                    # Exercise the AppImage shell packager up to its tool boundary,
                    # without downloading deployment tools or compiling the
                    # application. Stand-ins for the tools and the runtime sit
                    # where the packager caches the downloads for this
                    # architecture, and the variables that name local tools
                    # point at them. Only the stand-in patchelf release goes
                    # through the pinned download.
                    tools = root / "target/appimage/tools"
                    tools.mkdir(parents=True, exist_ok=True)
                    deploy = tools / f"linuxdeploy-{machine}.AppImage"
                    deploy.write_text('''#!/usr/bin/env python3
import json, os, pathlib, shutil, subprocess, sys
patchelf = os.environ.get("PATCHELF")
version = subprocess.run([patchelf], capture_output=True, text=True, check=True).stdout.strip() if patchelf else None
with open(pathlib.Path(__file__).parent / "tool-runs.txt", "a") as runs:
    runs.write(json.dumps(["linuxdeploy", patchelf, os.environ.get("NO_STRIP"), version]) + "\\n")
appdir = pathlib.Path(sys.argv[sys.argv.index("--appdir") + 1])
library = pathlib.Path(sys.argv[sys.argv.index("--library") + 1])
assert library.name == "libxkbcommon-x11.so.0"
for name in ("libxkbcommon-x11.so.0", "libxkbcommon.so.0"):
    shutil.copyfile(library.parent / name, appdir / "usr/lib" / name)
(appdir / "com.flectar.mail.desktop").symlink_to("usr/share/applications/com.flectar.mail.desktop")
''')
                    pack = tools / f"appimagetool-{machine}.AppImage"
                    pack.write_text('''#!/usr/bin/env python3
import json, os, pathlib, sys
with open(pathlib.Path(__file__).parent / "tool-runs.txt", "a") as runs:
    runs.write(json.dumps(["appimagetool"]) + "\\n")
arguments = sys.argv[1:]
runtime = pathlib.Path(arguments.pop(arguments.index("--runtime-file") + 1))
arguments.remove("--runtime-file")
appdir, output = map(pathlib.Path, arguments)
output.write_text(json.dumps({
    "version": os.environ.get("VERSION"),
    "runtime": runtime.read_text(),
    "desktop": (appdir / "com.flectar.mail.desktop").read_text(),
    "metainfo": (appdir / "usr/share/metainfo/com.flectar.mail.metainfo.xml").read_text(),
}))
''')
                    deploy.chmod(0o755)
                    pack.chmod(0o755)
                    runtime = tools / f"runtime-{machine}"
                    runtime.write_text(f"{machine} runtime")
                    stand_ins = {"LINUXDEPLOY": str(deploy), "APPIMAGETOOL": str(pack), "APPIMAGE_RUNTIME": str(runtime)}
                    result = subprocess.run(
                        ["bash", str(root / "scripts/build-appimage.sh")], cwd=root,
                        env={**environment, **stand_ins}, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertRegex(
                        urls.read_text(),
                        rf"^https://github\.com/NixOS/patchelf/releases/download/([^/]+)/patchelf-\1-{machine}\.tar\.gz\n$",
                    )
                    urls.unlink()
                    # linuxdeploy runs the patchelf unpacked from the pinned
                    # release, never the old one it bundles, and strips nothing.
                    unpacked = tools / f"patchelf-{machine}/bin/patchelf"
                    runs = [json.loads(line) for line in (tools / "tool-runs.txt").read_text().splitlines()]
                    self.assertEqual(runs, [
                        ["linuxdeploy", str(unpacked), "1", "patchelf stand-in"], ["appimagetool"],
                    ])
                    packaged = json.loads((root / "target/appimage/flectar-mail.AppImage").read_text())
                    # The runtime is always given, never left to appimagetool.
                    self.assertEqual(packaged["runtime"], f"{machine} runtime")
                    self.assertEqual(packaged["version"], "0.1.0-alpha.1")
                    self.assertIn("X-AppImage-Version=0.1.0-alpha.1\n", packaged["desktop"])
                    self.assertIn(f"X-AppImage-Arch={machine}\n", packaged["desktop"])
                    release = ET.fromstring(packaged["metainfo"]).find("./releases/release")
                    self.assertEqual(release.get("version"), "0.1.0-alpha.1")
                    self.assertEqual(release.get("type"), "development")

                    # Both packages carry this architecture's PDFium, and every
                    # staged ELF file is checked for the machine's page sizes.
                    self.assertEqual((root / "pdfium-targets.txt").read_text().split(), [pdfium, pdfium])
                    calls = [
                        json.loads(line)
                        for line in (root / "linux-elf-calls.jsonl").read_text().splitlines()
                    ]
                    executable = str(root / "target/release/flectar-mail")
                    self.assertEqual(calls, [
                        ["arch", executable],
                        ["verify", str(root / "target/deb/debian/flectar-mail")],
                        ["arch", executable],
                        ["verify", str(root / "target/appimage/flectar-mail.AppDir")],
                        ["verify", str(root / "target/appimage/.flectar-mail.AppImage.new")],
                    ])

                    # Without stand-ins the packager downloads each tool from its
                    # pinned release. A file that misses its checksum is never
                    # run or embedded, whether downloaded or already cached.
                    # Each round names the tools before one, so that one is
                    # the download that fails.
                    (tools / "tool-runs.txt").unlink()
                    (tools / f"patchelf-{machine}.tar.gz").write_bytes(b"damaged")
                    stand_ins["PATCHELF"] = str(unpacked)
                    # Reuse the executable rather than count another build.
                    (root / "target/release/flectar-mail").chmod(0o755)
                    downloads = (
                        ("LINUXDEPLOY", rf"linuxdeploy/linuxdeploy/releases/download/[^/]+/linuxdeploy-{machine}\.AppImage"),
                        ("PATCHELF", rf"NixOS/patchelf/releases/download/([^/]+)/patchelf-\1-{machine}\.tar\.gz"),
                        ("APPIMAGETOOL", rf"AppImage/appimagetool/releases/download/[^/]+/appimagetool-{machine}\.AppImage"),
                        ("APPIMAGE_RUNTIME", rf"AppImage/type2-runtime/releases/download/[^/]+/runtime-{machine}"),
                    )
                    for index, (name, url) in enumerate(downloads):
                        earlier = {key: stand_ins[key] for key, _ in downloads[:index]}
                        result = subprocess.run(
                            ["bash", str(root / "scripts/build-appimage.sh")], cwd=root,
                            env={**environment, **earlier, "FLECTAR_SKIP_BUILD": "1", "CURL_SERVES_JUNK": "1"},
                            capture_output=True, text=True,
                        )
                        self.assertNotEqual(result.returncode, 0, name)
                        self.assertIn("does not match its pinned SHA-256 checksum", result.stderr, name)
                        self.assertRegex(urls.read_text(), rf"^https://github\.com/{url}\n$")
                        urls.unlink()
                        self.assertFalse((tools / "tool-runs.txt").exists(), name)
                    self.assertNotIn("/continuous/", (root / "scripts/build-appimage.sh").read_text())
                    self.assertEqual([path.name for path in tools.glob("*.new")], [])

            # Both normal package commands must include the optional runtime
            # choice, even though their builds disable Cargo's default features.
            invocations = [
                json.loads(line)
                for line in (root / "cargo-args.jsonl").read_text().splitlines()
            ]
            self.assertEqual(len(invocations), 4)
            for args in invocations:
                enabled = {
                    feature
                    for index, arg in enumerate(args)
                    if arg == "--features"
                    for feature in args[index + 1].split(",")
                }
                self.assertTrue({"remote-content", "gpu-renderer"} <= enabled)

    def test_versions_and_tags(self):
        for version in ("0.1.0", "1.2.3-alpha.1", "1.2.3-beta.2", "1.2.3-rc.3"):
            with self.subTest(version=version):
                result = metadata(version, f"v{version}")
                self.assertEqual(result["prerelease"], str("-" in version).lower())
                self.assertEqual(result["native_version"], version.split("-")[0])
        for version, tag in (
            ("0.1.0", "v0.2.0"), ("0.1.0-beta.1", "v0.1.0"),
            ("0.1.0-beta.01", None), ("0.1.0-beta.0", None),
            ("01.2.3", None), ("1.2.3-nightly", None), ("1.2.3+build", None),
        ):
            with self.subTest(version=version, tag=tag), self.assertRaises(ValueError):
                metadata(version, tag)

    def test_release_tags_must_be_on_main(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory, "repository")
            root.mkdir()
            git(root, "init", "--quiet", "--initial-branch=main")
            git(root, "commit", "--quiet", "--allow-empty", "--message=base")
            base = git(root, "rev-parse", "HEAD")
            with self.assertRaisesRegex(ValueError, "Fetch main"):
                on_main(cwd=root)
            git(root, "update-ref", "refs/remotes/origin/main", base)
            on_main(cwd=root)
            # Main may move on after the tag.
            git(root, "commit", "--quiet", "--allow-empty", "--message=later")
            git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
            on_main(base, cwd=root)

            git(root, "checkout", "--quiet", "-b", "side", base)
            git(root, "commit", "--quiet", "--allow-empty", "--message=side")
            with self.assertRaisesRegex(ValueError, "not on main"):
                on_main(cwd=root)
            # A tag named like main's remote-tracking branch wins over it for
            # git's short names, so the check must not use one.
            git(root, "tag", "origin/main")
            self.assertEqual(git(root, "rev-parse", "origin/main"), git(root, "rev-parse", "HEAD"))
            with self.assertRaisesRegex(ValueError, "not on main"):
                on_main(cwd=root)

            # A shallow checkout cannot tell, so it refuses rather than guess.
            shallow = Path(directory, "shallow")
            git(directory, "clone", "--quiet", "--depth=1", "--branch=main", root.as_uri(), str(shallow))
            with self.assertRaisesRegex(ValueError, "whole history"):
                on_main(cwd=shallow)

    def test_store_versions_order_like_android_version_codes(self):
        versions = (
            "0.1.0-alpha.8", "0.1.0-alpha.999", "0.1.0-beta.1", "0.1.0-beta.999",
            "0.1.0-rc.1", "0.1.0-rc.999", "0.1.0", "0.1.1-alpha.1", "0.1.1",
            "0.2.0-alpha.1", "0.99.99", "1.0.0-alpha.1", "20.99.99",
        )
        store = [tuple(map(int, metadata(version)["msix_version"].split("."))) for version in versions]
        self.assertEqual(store, sorted(set(store)))
        self.assertEqual(
            sorted(versions, key=android_version_code),
            sorted(versions, key=lambda version: tuple(map(int, metadata(version)["msix_version"].split(".")))),
        )
        # The Store reserves the last part and rejects a zero first part.
        for parts in store:
            self.assertEqual(len(parts), 4)
            self.assertGreater(parts[0], 0)
            self.assertEqual(parts[3], 0)
            self.assertTrue(all(part <= 65535 for part in parts))
        self.assertEqual(metadata("0.1.0-alpha.8")["msix_version"], "1.100.8.0")
        self.assertEqual(metadata("0.1.0")["msix_version"], "1.100.9999.0")
        for version in ("21.0.0", "0.100.0", "0.0.100", "0.1.0-alpha.1000"):
            with self.subTest(version=version), self.assertRaises(ValueError):
                metadata(version)

    def test_store_package_layout_and_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            layout = root / "package/windows"
            (layout / "LICENSES").mkdir(parents=True)
            names = ("flectar-mail.exe", "flectar-mail-look.dll", "pdfium.dll", "dxcompiler.dll", "LICENSE", "LICENSES/MIT.txt")
            for name in names:
                (layout / name).write_text(name)
            # Stand-ins for the Windows SDK tools record their arguments and
            # keep what they would have packaged.
            tools = root / "tools"
            tools.mkdir()
            calls = root / "calls.jsonl"
            for name, body in (
                ("makepri", """
if sys.argv[1] == "createconfig":
    path = Path(sys.argv[sys.argv.index("/cf") + 1])
    path.write_text('<resources targetOsVersion="10.0.0" majorVersion="1"><index root="\\\\" startIndexAt="\\\\"/>'
                    '<packaging><autoResourcePackage qualifier="Scale"/></packaging></resources>')
else:
    indexed = Path(sys.argv[sys.argv.index("/pr") + 1])
    config = Path(sys.argv[sys.argv.index("/cf") + 1]).read_text()
    Path(sys.argv[sys.argv.index("/of") + 1]).write_text(json.dumps({
        "indexed": sorted(str(path.relative_to(indexed)) for path in indexed.rglob("*") if path.is_file()),
        "config": config,
    }))
"""),
                ("makeappx", """
if sys.argv[1] == "pack":
    source = Path(sys.argv[sys.argv.index("/d") + 1])
    keep = Path(os.environ["KEEP"]) / Path(sys.argv[sys.argv.index("/p") + 1]).name
    shutil.copytree(source, keep)
    Path(sys.argv[sys.argv.index("/p") + 1]).write_text("msix")
else:
    source = Path(sys.argv[sys.argv.index("/d") + 1])
    Path(sys.argv[sys.argv.index("/p") + 1]).write_text(json.dumps(sorted(path.name for path in source.iterdir())))
"""),
            ):
                tool = tools / name
                tool.write_text(
                    "#!/usr/bin/env python3\n"
                    "import json, os, shutil, sys\nfrom pathlib import Path\n"
                    f"with open({str(calls)!r}, 'a') as output:\n"
                    f"    output.write(json.dumps([{name!r}, *sys.argv[1:]]) + '\\n')\n" + body
                )
                tool.chmod(0o755)
            keep = root / "kept"
            keep.mkdir()
            environment = {**os.environ, "MAKEAPPX": str(tools / "makeappx"),
                           "MAKEPRI": str(tools / "makepri"), "KEEP": str(keep), "GITHUB_ACTIONS": ""}
            build = [sys.executable, str(SCRIPTS / "build-msix.py")]
            for arch in ("x64", "arm64"):
                result = subprocess.run(
                    [*build, "pack", "--arch", arch, "--version", "1.100.8.0", str(layout),
                     str(root / f"out/flectar-mail-{arch}.msix")],
                    env=environment, capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("placeholder identity", result.stdout)
                packaged = keep / f"flectar-mail-{arch}.msix"
                self.assertEqual((packaged / "flectar-mail.exe").read_text(), "flectar-mail.exe")
                self.assertEqual((packaged / "flectar-mail-look.dll").read_text(), "flectar-mail-look.dll")
                self.assertEqual((packaged / "dxcompiler.dll").read_text(), "dxcompiler.dll")
                self.assertTrue((packaged / "LICENSES/MIT.txt").is_file())
                manifest = ET.parse(packaged / "AppxManifest.xml").getroot()
                ns = {
                    "m": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
                    "uap": "http://schemas.microsoft.com/appx/manifest/uap/windows10",
                    "uap3": "http://schemas.microsoft.com/appx/manifest/uap/windows10/3",
                    "uap5": "http://schemas.microsoft.com/appx/manifest/uap/windows10/5",
                }
                identity = manifest.find("m:Identity", ns)
                self.assertEqual(identity.get("Version"), "1.100.8.0")
                self.assertEqual(identity.get("ProcessorArchitecture"), arch)
                # Every logo the manifest names resolves to packaged variants.
                visuals = manifest.find("m:Applications/m:Application/uap:VisualElements", ns)
                logos = [manifest.find("m:Properties/m:Logo", ns).text,
                         visuals.get("Square150x150Logo"), visuals.get("Square44x44Logo")]
                for logo in logos:
                    stem = Path(logo.replace("\\", "/"))
                    variants = list((packaged / stem.parent).glob(f"{stem.stem}.*.png"))
                    self.assertTrue(variants, logo)
                # resources.pri indexes only the logos, without split resource packages.
                pri = json.loads((packaged / "resources.pri").read_text())
                self.assertTrue(pri["indexed"])
                self.assertTrue(all(name.startswith("Assets/") for name in pri["indexed"]))
                self.assertNotIn("packaging", pri["config"])
                # Mail links arrive the way the app accepts them, as the
                # whole command line after its option, with a packaged logo.
                protocols = manifest.findall(
                    "m:Applications/m:Application/m:Extensions/uap3:Extension/uap3:Protocol", ns,
                )
                self.assertEqual([protocol.get("Name") for protocol in protocols], ["mailto", "mid"])
                for protocol in protocols:
                    option, link = protocol.get("Parameters").split(" ")
                    self.assertIn(
                        f'MAILTO_OPTION: &str = "{option}"',
                        (SCRIPTS.parent / "src/mailto_links.rs").read_text(),
                    )
                    self.assertEqual(link, '"%1"')
                    logo = Path(protocol.find("uap:Logo", ns).text.replace("\\", "/"))
                    self.assertTrue(list((packaged / logo.parent).glob(f"{logo.stem}.*.png")), logo)
                # The package has the icon of the entry in the jump list too.
                icon = re.search(r'"ms-appx:///(Assets/\w+)\.png"',
                                 (SCRIPTS.parent / "src/jump_list.rs").read_text()).group(1)
                self.assertTrue(list(packaged.glob(f"{icon}.*.png")), icon)
            # The startup task is the one the app enables, and its launch
            # starts in the background like the other sign-in entries.
            autostart = (SCRIPTS.parent / "src/autostart.rs").read_text()
            extension = manifest.find("m:Applications/m:Application/m:Extensions/uap5:Extension", ns)
            self.assertEqual(extension.get("Category"), "windows.startupTask")
            self.assertEqual(extension.get("Executable"), "flectar-mail.exe")
            task = extension.find("uap5:StartupTask", ns).get("TaskId")
            self.assertIn(f'h!("{task}")', autostart)
            parameters = extension.get("{http://schemas.microsoft.com/appx/manifest/uap/windows10/10}Parameters")
            self.assertIn(f'BACKGROUND_ARGUMENT: &str = "{parameters}"', autostart)

            result = subprocess.run(
                [*build, "bundle", "--version", "1.100.8.0", str(root / "out/flectar-mail.msixbundle"),
                 str(root / "out/flectar-mail-x64.msix"), str(root / "out/flectar-mail-arm64.msix")],
                env=environment, capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(json.loads((root / "out/flectar-mail.msixbundle").read_text()),
                             ["flectar-mail-arm64.msix", "flectar-mail-x64.msix"])
            bundled = [json.loads(line) for line in calls.read_text().splitlines()][-1]
            self.assertEqual(bundled[:5], ["makeappx", "bundle", "/o", "/bv", "1.100.8.0"])

            # The Store rejects a zero first part, a nonzero last part and parts over 65535.
            for version in ("0.100.8.0", "1.100.8.1", "1.70000.8.0", "1.100.8"):
                with self.subTest(version=version):
                    result = subprocess.run(
                        [*build, "pack", "--arch", "x64", "--version", version, str(layout),
                         str(root / "out/rejected.msix")],
                        env=environment, capture_output=True, text=True,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Major.Minor.Build.0", result.stderr)
            for name in ("pdfium.dll", "dxcompiler.dll"):
                with self.subTest(missing=name):
                    (layout / name).unlink()
                    result = subprocess.run(
                        [*build, "pack", "--arch", "x64", "--version", "1.100.8.0", str(layout),
                         str(root / "out/incomplete.msix")],
                        env=environment, capture_output=True, text=True,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"{name} is missing", result.stderr)
                    (layout / name).write_text(name)

    def test_managed_windows_bundle_uses_the_organizations_identity(self):
        msix = load_script("build-msix")
        publisher = 'CN="Reyes, Ana", O=Salt & Co, C=ES'
        display_name = "Salt & Co"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "mail.msixbundle"
            archives = {}
            for arch in ("x64", "arm64"):
                archives[arch] = root / f"{arch}.zip"
                with zipfile.ZipFile(archives[arch], "w") as archive:
                    archive.writestr("flectar-mail.exe", arch)

            def pack(archive, text, package):
                arch = archive.read("flectar-mail.exe").decode()
                # The exact certificate subject survives XML quoting. All
                # extensions and their original namespace prefixes survive too.
                original = msix.manifest("1.100.1002.0", arch)
                expected = ET.fromstring(original)
                identity = expected.find(f"{msix.MANIFEST}Identity")
                self.assertNotEqual(identity.get("Name"), "Flectar.FlectarMail.Managed")
                identity.set("Name", "Flectar.FlectarMail.Managed")
                identity.set("Publisher", publisher)
                expected.find(f"{msix.MANIFEST}Properties/{msix.MANIFEST}PublisherDisplayName").text = display_name
                self.assertEqual(ET.tostring(ET.fromstring(text)), ET.tostring(expected))
                for prefix in expected.get("IgnorableNamespaces").split():
                    self.assertIn(f"xmlns:{prefix}=", text)
                package.write_text(arch)

            def bundle(version, packages, staged):
                self.assertEqual(version, "1.100.1002.0")
                self.assertEqual(sorted(path.read_text() for path in packages), ["arm64", "x64"])
                staged.write_text("bundle")

            with (patch.object(msix, "sdk_tool") as sdk,
                  patch.object(msix, "release_archives", return_value=archives) as download,
                  patch.object(msix, "pack", pack), patch.object(msix, "bundle", bundle)):
                for subject, label in (("", display_name), (msix.PLACEHOLDER_PUBLISHER, display_name), (publisher, " ")):
                    with self.subTest(subject=subject, label=label), self.assertRaises(ValueError):
                        msix.managed("0.1.0-beta.2", subject, label, output)
                with self.assertRaises(ValueError):
                    msix.managed("../version", publisher, display_name, output)
                for missing in ("makeappx.exe", "makepri.exe"):
                    def find_tool(name):
                        if name == missing:
                            raise FileNotFoundError(name)
                        return name

                    sdk.side_effect = find_tool
                    with self.assertRaisesRegex(FileNotFoundError, missing):
                        msix.managed("0.1.0-beta.2", publisher, display_name, output)
                sdk.side_effect = None
                download.assert_not_called()
                version = msix.managed("0.1.0-beta.2", publisher, display_name, output)
                self.assertEqual(version, "1.100.1002.0")
                self.assertEqual(output.read_text(), "bundle")
                with self.assertRaises(ValueError):
                    msix.managed("0.1.0-beta.2", publisher, display_name, output)
                download.assert_called_once()

                def interrupted(version, packages, staged):
                    staged.write_text("partial bundle")
                    raise subprocess.CalledProcessError(1, "makeappx")

                with patch.object(msix, "bundle", interrupted), self.assertRaises(subprocess.CalledProcessError):
                    msix.managed("0.1.0-beta.2", publisher, display_name, root / "interrupted.msixbundle")
                self.assertEqual(set(root.iterdir()), {output, *archives.values()})

    def test_managed_windows_downloads_must_match_the_attested_release(self):
        msix = load_script("build-msix")
        with (tempfile.TemporaryDirectory() as directory, patch.object(msix, "run") as run,
              patch.object(msix.shutil, "which", return_value=None) as which):
            root = Path(directory)
            with self.assertRaisesRegex(FileNotFoundError, "GitHub CLI"):
                msix.release_archives("0.1.0-beta.2", root)
            run.assert_not_called()
            which.return_value = "gh"
            archives = {arch: root / f"flectar-mail-0.1.0-beta.2-windows-{arch}.zip" for arch in ("x64", "arm64")}
            checksums = root / "SHA256SUMS"
            lines = []
            for arch, path in archives.items():
                path.write_bytes(arch.encode())
                lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n")
            checksums.write_text("".join(lines))
            self.assertEqual(msix.release_archives("0.1.0-beta.2", root), archives)
            run.assert_called_with(
                "gh", "attestation", "verify", checksums, "--hostname", "github.com", "--repo", "flectar/mail",
                "--signer-workflow", "flectar/mail/.github/workflows/native-platforms.yml",
                "--source-ref", "refs/tags/v0.1.0-beta.2", "--deny-self-hosted-runners",
            )
            # Even two genuine downloads can't trade names.
            archives["arm64"].write_bytes(archives["x64"].read_bytes())
            with self.assertRaisesRegex(ValueError, "arm64"):
                msix.release_archives("0.1.0-beta.2", root)
            archives["arm64"].write_bytes(b"arm64")
            run.side_effect = [None, subprocess.CalledProcessError(1, "gh attestation verify")]
            with self.assertRaises(subprocess.CalledProcessError):
                msix.release_archives("0.1.0-beta.2", root)

    def test_windows_packages_stage_the_pinned_shader_compiler(self):
        stage_dxc = load_script("stage-dxc")
        package = io.BytesIO()
        with zipfile.ZipFile(package, "w") as archive:
            for arch in ("x64", "arm64"):
                archive.writestr(f"build/native/bin/{arch}/dxcompiler.dll", f"compiler {arch}")
                archive.writestr(f"build/native/bin/{arch}/dxil.dll", f"validator {arch}")
            archive.writestr("LICENSE-LLVM.txt", "NCSA")
            archive.writestr("LICENSE-MS.txt", "Microsoft terms")
        data = package.getvalue()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "dxc.nupkg").write_bytes(data)
            with patch.object(stage_dxc, "CHECKSUM", hashlib.sha256(data).hexdigest()):
                for arch in ("x64", "arm64"):
                    with self.subTest(arch=arch):
                        layout = root / arch
                        stage_dxc.stage(arch, layout, root / "dxc.nupkg")
                        notices = layout / "LICENSES/DirectX Shader Compiler"
                        self.assertEqual(
                            sorted(str(path.relative_to(layout)) for path in layout.rglob("*") if path.is_file()),
                            sorted(["dxcompiler.dll", str(notices.relative_to(layout) / "LICENSE-LLVM.txt"),
                                    str(notices.relative_to(layout) / "build.json")]),
                        )
                        self.assertEqual((layout / "dxcompiler.dll").read_text(), f"compiler {arch}")
                        self.assertEqual((notices / "LICENSE-LLVM.txt").read_text(), "NCSA")
                        self.assertEqual(json.loads((notices / "build.json").read_text())["url"], stage_dxc.URL)
            # The pinned digest guards the download as well as a local copy.
            with patch.object(stage_dxc.urllib.request, "urlopen", return_value=io.BytesIO(data)):
                with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                    stage_dxc.stage("x64", root / "rejected")
            self.assertFalse((root / "rejected").exists())
        self.assertIn(stage_dxc.VERSION, stage_dxc.URL)
        workflow = (SCRIPTS.parent / ".github/workflows/native-platforms.yml").read_text()
        self.assertIn("python scripts/stage-dxc.py $env:ARCH target/package/windows", workflow)
        notices = (SCRIPTS.parent / "THIRD_PARTY_NOTICES.md").read_text()
        self.assertIn(f"Microsoft.Direct3D.DXC {stage_dxc.VERSION}", notices)

    def test_ios_app_packages_into_an_unsigned_ipa(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            app = root / "FlectarMail.app"
            (app / "Frameworks/PDFium.framework").mkdir(parents=True)
            (app / "Licenses/Flectar Mail/LICENSES").mkdir(parents=True)
            info = {
                "CFBundleExecutable": "FlectarMail",
                "CFBundleIdentifier": "com.flectar.mail",
                "CFBundleShortVersionString": "0.1.0",
                "CFBundleVersion": "1000008",
                "MinimumOSVersion": "17.0",
            }
            # Xcode writes the built Info.plist in binary form.
            (app / "Info.plist").write_bytes(plistlib.dumps(info, fmt=plistlib.FMT_BINARY))
            for name, mode in (
                ("FlectarMail", 0o755),
                ("Frameworks/PDFium.framework/PDFium", 0o755),
                *((name, 0o644) for name in ios_release.LICENSE_FILES),
            ):
                (app / name).write_bytes(name.encode())
                (app / name).chmod(mode)
            ipa = root / "app.ipa"
            with patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1767225600"}):
                ios_release.write_ipa(app, ipa, "0.1.0", "1000008")
                first = ipa.read_bytes()
                (app / "FlectarMail").touch()
                ios_release.write_ipa(app, ipa, "0.1.0", "1000008")
            # The same app always packages into the same IPA.
            self.assertEqual(ipa.read_bytes(), first)
            self.assertEqual(list(root.glob("*.partial")), [])
            with zipfile.ZipFile(ipa) as archive:
                entries = {entry.filename: entry for entry in archive.infolist()}
                self.assertEqual(plistlib.loads(archive.read("Payload/FlectarMail.app/Info.plist")), info)
            self.assertEqual(sorted(entries), [
                "Payload/",
                "Payload/FlectarMail.app/",
                "Payload/FlectarMail.app/FlectarMail",
                "Payload/FlectarMail.app/Frameworks/",
                "Payload/FlectarMail.app/Frameworks/PDFium.framework/",
                "Payload/FlectarMail.app/Frameworks/PDFium.framework/PDFium",
                "Payload/FlectarMail.app/Info.plist",
                "Payload/FlectarMail.app/Licenses/",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/LICENSE",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/LICENSES/",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/LICENSING.md",
                "Payload/FlectarMail.app/Licenses/Flectar Mail/THIRD_PARTY_NOTICES.md",
            ])
            # Executables stay executable.
            for name, mode in (
                ("FlectarMail", 0o755),
                ("Frameworks/PDFium.framework/PDFium", 0o755),
                ("Licenses/Flectar Mail/LICENSE", 0o644),
            ):
                self.assertEqual(entries[f"Payload/FlectarMail.app/{name}"].external_attr >> 16 & 0o777, mode)
            self.assertEqual({entry.date_time for entry in entries.values()}, {(2026, 1, 1, 0, 0, 0)})

            # Another identity or version, or a missing executable, is refused.
            for key, value in (
                ("CFBundleIdentifier", "com.example.mail"),
                ("CFBundleShortVersionString", "1.0"),
                ("CFBundleVersion", "1"),
                ("MinimumOSVersion", None),
                ("CFBundleExecutable", "Missing"),
                ("CFBundleExecutable", None),
            ):
                with self.subTest(key=key, value=value):
                    changed = {**info, key: value}
                    (app / "Info.plist").write_bytes(plistlib.dumps({k: v for k, v in changed.items() if v is not None}))
                    with self.assertRaises(ValueError):
                        ios_release.write_ipa(app, root / "refused.ipa", "0.1.0", "1000008")
            (app / "Info.plist").write_bytes(plistlib.dumps(info))
            (app / "FlectarMail").chmod(0o644)
            with self.assertRaises(ValueError):
                ios_release.write_ipa(app, root / "refused.ipa", "0.1.0", "1000008")
            (app / "FlectarMail").chmod(0o755)
            # An app without one of its license notices is refused.
            for name in ios_release.LICENSE_FILES:
                with self.subTest(name=name):
                    notice = (app / name).read_bytes()
                    (app / name).unlink()
                    with self.assertRaisesRegex(ValueError, "lacks"):
                        ios_release.write_ipa(app, root / "refused.ipa", "0.1.0", "1000008")
                    (app / name).write_bytes(notice)
            # Sideloading tools sign the app; signing material and symbolic
            # links would not survive that.
            for name in ("_CodeSignature", "Frameworks/PDFium.framework/_CodeSignature", "embedded.mobileprovision"):
                with self.subTest(name=name):
                    (app / name).mkdir()
                    with self.assertRaisesRegex(ValueError, "unsigned"):
                        ios_release.write_ipa(app, root / "refused.ipa", "0.1.0", "1000008")
                    (app / name).rmdir()
            (app / "Frameworks/link").symlink_to("../FlectarMail")
            with self.assertRaisesRegex(ValueError, "symbolic link"):
                ios_release.write_ipa(app, root / "refused.ipa", "0.1.0", "1000008")
            (app / "Frameworks/link").unlink()
            self.assertFalse((root / "refused.ipa").exists())
            ios_release.write_ipa(app, root / "accepted.ipa", "0.1.0", "1000008")

    def test_ios_license_check_matches_what_the_project_bundles(self):
        # check_app's notices are the ones the Xcode project copies into the
        # app, so a notice added to or dropped from one is caught in the other.
        project = (SCRIPTS.parent / "platform/ios/project.yml").read_text()
        bundled = set(re.findall(r'cp (?:-R )?"\$SRCROOT/\.\./\.\./([^"]+)" "\$app_license_dir/\1"', project))
        prefix = "Licenses/Flectar Mail/"
        checked = set()
        for name in ios_release.LICENSE_FILES:
            self.assertTrue(name.startswith(prefix), name)
            source = name.removeprefix(prefix)
            checked.add(source.split("/")[0])
            # The source exists, so the copy can produce the checked file.
            self.assertTrue((SCRIPTS.parent / source).is_file(), source)
        self.assertEqual(checked, bundled)

    def test_only_the_ios_app_brings_the_chinese_font(self):
        # Other systems have a Chinese font the app can read, so their
        # packages go without these 8 MB.
        root = SCRIPTS.parent
        project = (root / "platform/ios/project.yml").read_text()
        fonts = re.findall(r"- path: \.\./\.\./(resources/fonts/noto-sans-sc/\S+)", project)
        self.assertEqual(len(fonts), 1)
        self.assertTrue((root / fonts[0]).is_file(), fonts[0])
        # The name src/platform/ios/fonts.rs looks for beside the program.
        self.assertIn(f'"{Path(fonts[0]).name}"', (root / "src/platform/ios/fonts.rs").read_text())
        readme = (root / "resources/fonts/noto-sans-sc/README.md").read_text()
        self.assertIn(hashlib.sha256((root / fonts[0]).read_bytes()).hexdigest(), readme)
        packaging = [
            *(path for path in SCRIPTS.iterdir()
              if path.suffix in (".sh", ".ps1", ".py") and path.name != Path(__file__).name),
            # The other hosts, whose folders a build also fills with its output.
            *(root / name for name in subprocess.run(
                ["git", "ls-files", "platform/android", "platform/macos", "platform/ohos", "platform/windows"],
                cwd=root, capture_output=True, text=True, check=True).stdout.splitlines()),
            *(root / "packaging").rglob("*.yml"),
            *(root / "resources/rpm").iterdir(),
            *(root / ".github/workflows").iterdir(),
            *(root / "ui").rglob("*.slint"),
        ]
        for path in packaging:
            with self.subTest(path=str(path.relative_to(root))):
                contents = path.read_bytes().lower()
                self.assertNotIn(b"noto-sans-sc", contents)
                self.assertNotIn(b"notosanssc", contents)

    def test_ios_packaging_stamps_the_release_version(self):
        # Run the real script with stand-ins for the Xcode tools, which only
        # exist on macOS.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            for name in ("package-ios.sh", "ios-release.py", "android-version-code.py",
                         "check-ios-privacy-manifest.py"):
                shutil.copyfile(SCRIPTS / name, root / "scripts" / name)
            (root / "Cargo.toml").write_text('[package]\nname = "flectar-mail"\nversion = "0.1.0-alpha.8"\n')
            manifest = SCRIPTS.parent / "platform/ios/PrivacyInfo.xcprivacy"
            tools = root / "bin"
            tools.mkdir()
            calls = root / "calls.log"
            (tools / "xcodegen").write_text(f'#!/bin/sh\necho "xcodegen $*" >> "{calls}"\n')
            # Build an app the way Xcode would with the given settings.
            (tools / "xcodebuild").write_text(f"""#!/usr/bin/env python3
import os, plistlib, sys
from pathlib import Path
with open({str(calls)!r}, "a") as log:
    log.write("xcodebuild " + " ".join(sys.argv[1:]) + "\\n")
arguments = sys.argv[1:]
settings = dict(argument.split("=", 1) for argument in arguments if "=" in argument)
app = Path(arguments[arguments.index("-archivePath") + 1], "Products/Applications/FlectarMail.app")
(app / "Frameworks/PDFium.framework").mkdir(parents=True)
for name in ("FlectarMail", "Frameworks/PDFium.framework/PDFium"):
    (app / name).write_bytes(b"binary")
    (app / name).chmod(0o755)
for name in {ios_release.LICENSE_FILES!r}:
    (app / name).parent.mkdir(parents=True, exist_ok=True)
    (app / name).write_text("notice")
(app / "PrivacyInfo.xcprivacy").write_bytes(Path({str(manifest)!r}).read_bytes())
(app / "Info.plist").write_bytes(plistlib.dumps({{
    "CFBundleExecutable": "FlectarMail",
    "CFBundleIdentifier": "com.flectar.mail",
    "CFBundleShortVersionString": settings["MARKETING_VERSION"],
    "CFBundleVersion": settings["CURRENT_PROJECT_VERSION"],
    "MinimumOSVersion": "17.0",
}}, fmt=plistlib.FMT_BINARY))
""")
            # `codesign --display` fails for unsigned code.
            (tools / "codesign").write_text('#!/bin/sh\n[ "${FAKE_SIGNED:-}" = 1 ]\n')
            # macOS's ditto, which zips the archive for the App Store job.
            (tools / "ditto").write_text(
                f'#!/bin/sh\necho "ditto $*" >> "{calls}"\nfor last; do :; done\n: > "$last"\n')
            # The stand-in binaries import nothing.
            (tools / "nm").write_text("#!/bin/sh\n")
            for tool in tools.iterdir():
                tool.chmod(0o755)
            environment = {**os.environ, "PATH": f"{tools}:{os.environ['PATH']}"}
            environment.pop("SOURCE_DATE_EPOCH", None)
            environment.pop("NM", None)
            result = subprocess.run(
                ["bash", "scripts/package-ios.sh", "out"], cwd=root, env=environment,
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("declares every required reason API it uses", result.stdout)
            with zipfile.ZipFile(root / "out/flectar-mail-ios-arm64.ipa") as archive:
                self.assertIn("Payload/FlectarMail.app/PrivacyInfo.xcprivacy", archive.namelist())
            with zipfile.ZipFile(root / "out/flectar-mail-ios-arm64.ipa") as archive:
                info = plistlib.loads(archive.read("Payload/FlectarMail.app/Info.plist"))
            # Prereleases share the numeric version; the build number orders them.
            self.assertEqual(info["CFBundleShortVersionString"], "0.1.0")
            self.assertEqual(info["CFBundleVersion"], str(android_version_code("0.1.0-alpha.8")))
            log = calls.read_text()
            self.assertIn(f"xcodegen generate --spec {root}/platform/ios/project.yml", log)
            self.assertIn("CODE_SIGNING_ALLOWED=NO", log)
            self.assertIn(f"-archivePath {root}/out/FlectarMail.xcarchive", log)
            # The App Store job signs this same archive rather than building again.
            self.assertIn(f"ditto -c -k --sequesterRsrc --keepParent {root}/out/FlectarMail.xcarchive "
                          f"{root}/out/flectar-mail-ios-archive.zip", log)
            self.assertTrue((root / "out/flectar-mail-ios-archive.zip").exists())

            # A release builds the app and its Apple-style look in two jobs
            # at once. One stops at the archive, and a third job packages it,
            # without building again, into the same IPA.
            result = subprocess.run(
                ["bash", "scripts/package-ios.sh", "built", "--archive-only"], cwd=root, env=environment,
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue((root / "built/FlectarMail.xcarchive/Products/Applications/FlectarMail.app").is_dir())
            self.assertFalse((root / "built/flectar-mail-ios-arm64.ipa").exists())
            builds = calls.read_text().count("xcodebuild ")
            result = subprocess.run(
                ["bash", "scripts/package-ios.sh", "packaged", "--archive", "built/FlectarMail.xcarchive"],
                cwd=root, env=environment, capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(calls.read_text().count("xcodebuild "), builds)
            self.assertEqual((root / "packaged/flectar-mail-ios-arm64.ipa").read_bytes(),
                             (root / "out/flectar-mail-ios-arm64.ipa").read_bytes())
            result = subprocess.run(
                ["bash", "scripts/package-ios.sh", "missing", "--archive", "nowhere.xcarchive"],
                cwd=root, env=environment, capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("holds no FlectarMail.app", result.stderr)

            result = subprocess.run(
                ["bash", "scripts/package-ios.sh", "signed"], cwd=root,
                env={**environment, "FAKE_SIGNED": "1"}, capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("must be unsigned", result.stderr)
            self.assertFalse((root / "signed/flectar-mail-ios-arm64.ipa").exists())

    def test_macos_app_signs_with_the_hardened_runtime(self):
        # Run the real script with stand-ins for the macOS tools.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in (
                "scripts/package-macos.sh", "scripts/macos-disk-image.sh", "platform/macos/Info.plist.in",
                "platform/macos/com.flectar.mail.start.plist", "platform/macos/com.flectar.mail.login.plist",
                "platform/macos/flectar-mail.entitlements",
                "LICENSE", "THIRD_PARTY_NOTICES.md",
                "resources/fonts/google-sans-flex/OFL.txt", "resources/fonts/google-sans-flex/README.md",
                "resources/fonts/noto-emoji/OFL.txt", "resources/fonts/noto-emoji/README.md",
            ):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(SCRIPTS.parent / name, root / name)
            shutil.copytree(SCRIPTS.parent / "LICENSES", root / "LICENSES")
            (root / "Cargo.toml").write_text('[package]\nname = "flectar-mail"\nversion = "0.1.0-beta.1"\n')
            binary = root / "flectar-mail"
            binary.write_bytes(b"binary")
            binary.chmod(0o755)
            calls = root / "calls.jsonl"
            (root / "scripts/stage-pdfium.py").write_text(
                "import pathlib, sys\n"
                "destination = pathlib.Path(sys.argv[2])\n"
                "destination.mkdir(parents=True, exist_ok=True)\n"
                "(destination / 'libpdfium.dylib').write_bytes(b'library')\n"
            )
            (root / "scripts/test-pdf-preview.py").write_text(
                "import json, sys\n"
                f"with open({str(calls)!r}, 'a') as log:\n"
                "    log.write(json.dumps(['test-pdf-preview', *sys.argv[1:]]) + '\\n')\n"
            )
            tools = root / "bin"
            tools.mkdir()
            (tools / "plutil").write_text(
                "#!/usr/bin/env python3\n"
                "import plistlib, sys\n"
                "assert sys.argv[1] == '-lint'\n"
                "with open(sys.argv[2], 'rb') as stream:\n"
                "    plistlib.load(stream)\n"
            )
            (tools / "iconutil").write_text(
                "#!/usr/bin/env python3\n"
                "import pathlib, sys\n"
                "pathlib.Path(sys.argv[sys.argv.index('-o') + 1]).write_bytes(b'icons')\n"
            )
            (tools / "ditto").write_text(
                "#!/usr/bin/env python3\n"
                "import pathlib, shutil, sys\n"
                "if '-c' in sys.argv:\n"
                "    pathlib.Path(sys.argv[-1]).write_bytes(b'archive')\n"
                "else:\n"
                "    shutil.copytree(sys.argv[-2], sys.argv[-1], symlinks=True)\n"
            )
            (tools / "hdiutil").write_text(
                "#!/usr/bin/env python3\n"
                "import pathlib, sys\n"
                "if sys.argv[1] == 'create':\n"
                "    pathlib.Path(sys.argv[-1]).write_bytes(b'disk image')\n"
            )
            # Describes a signature as `codesign --display` does, with the
            # runtime flag when the last signing of that path asked for it.
            (tools / "codesign").write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "arguments = sys.argv[1:]\n"
                f"log = {str(calls)!r}\n"
                "with open(log, 'a') as stream:\n"
                "    stream.write(json.dumps(['codesign', *arguments]) + '\\n')\n"
                "if '--display' in arguments:\n"
                "    with open(log) as stream:\n"
                "        signings = [c for c in map(json.loads, stream) if '--sign' in c and c[-1] == arguments[-1]]\n"
                "    runtime = 'runtime' in signings[-1] and not os.environ.get('FAKE_NO_RUNTIME')\n"
                "    flags = '0x10002(adhoc,runtime)' if runtime else '0x2(adhoc)'\n"
                "    print(f'CodeDirectory v=20500 size=99 flags={flags} hashes=1+7', file=sys.stderr)\n"
            )
            (tools / "lipo").write_text(
                "#!/usr/bin/env python3\n"
                "import os, sys\n"
                "assert sys.argv[1] == '-archs'\n"
                "print(os.environ.get('FAKE_ARCHITECTURE', 'arm64'))\n"
            )
            # An Apple silicon Mac, which can run the app it packages.
            (tools / "sysctl").write_text("#!/bin/sh\necho 1\n")
            for tool in tools.iterdir():
                tool.chmod(0o755)
            environment = {**os.environ, "PATH": f"{tools}:{os.environ['PATH']}"}
            command = ["bash", "scripts/package-macos.sh", str(binary), str(root / "out"), "arm64"]
            result = subprocess.run(command, cwd=root, env=environment, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            app = str(root / "out/Flectar Mail.app")
            entitlements = str(root / "platform/macos/flectar-mail.entitlements")
            log = [json.loads(line) for line in calls.read_text().splitlines()]
            self.assertEqual(log, [
                ["codesign", "--force", "--sign", "-", f"{app}/Contents/Frameworks/libpdfium.dylib"],
                ["codesign", "--force", "--options", "runtime", "--entitlements", entitlements, "--sign", "-", app],
                ["codesign", "--display", "--verbose=2", app],
                # The PDF worker must still load PDFium under the hardened runtime.
                ["test-pdf-preview", f"{app}/Contents/MacOS/flectar-mail"],
                ["codesign", "--verify", "--deep", "--strict", app],
            ])
            # The only exception lets the worker load the ad-hoc signed PDFium.
            # Dynamic linker variables, JIT and unsigned memory stay off.
            with open(entitlements, "rb") as stream:
                self.assertEqual(plistlib.load(stream), {"com.apple.security.cs.disable-library-validation": True})

            calls.unlink()
            result = subprocess.run(
                command, cwd=root, env={**environment, "FAKE_NO_RUNTIME": "1"}, capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("not signed with the hardened runtime", result.stderr)
            self.assertNotIn("test-pdf-preview", calls.read_text())

            # An app built for the other kind of Mac is refused.
            result = subprocess.run(
                command, cwd=root, env={**environment, "FAKE_ARCHITECTURE": "x86_64"}, capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("is built for x86_64, not arm64", result.stderr)

            # With the library of the Apple-style look, which is signed like
            # PDFium and then started from in the signed app.
            for test in ("test-macos-look", "test-look-start-guard"):
                (root / f"scripts/{test}.py").write_text(
                    "import json, sys\n"
                    f"with open({str(calls)!r}, 'a') as log:\n"
                    f"    log.write(json.dumps([{test!r}, *sys.argv[1:]]) + '\\n')\n"
                )
            look = root / "libflectar_mail.dylib"
            look.write_bytes(b"look")
            otool = tools / "otool"
            otool.write_text(
                "#!/usr/bin/env python3\n"
                "import os, sys\n"
                "print(sys.argv[-1] + ':')\n"
                "print(os.environ['FAKE_LIBRARY_NAME'])\n"
            )
            otool.chmod(0o755)
            packaged = f"{app}/Contents/Frameworks/libflectar-mail-look.dylib"
            name = "@executable_path/../Frameworks/libflectar-mail-look.dylib"
            calls.unlink()
            result = subprocess.run(
                [*command, str(look)], cwd=root, env={**environment, "FAKE_LIBRARY_NAME": name},
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(Path(packaged).read_bytes(), b"look")
            self.assertEqual([json.loads(line) for line in calls.read_text().splitlines()], [
                ["codesign", "--force", "--sign", "-", f"{app}/Contents/Frameworks/libpdfium.dylib"],
                ["codesign", "--force", "--sign", "-", packaged],
                ["codesign", "--force", "--options", "runtime", "--entitlements", entitlements, "--sign", "-", app],
                ["codesign", "--display", "--verbose=2", app],
                ["test-pdf-preview", f"{app}/Contents/MacOS/flectar-mail"],
                ["test-macos-look", app],
                ["test-look-start-guard", app],
                ["codesign", "--verify", "--deep", "--strict", app],
            ])
            # A library still named by where it was built is refused.
            result = subprocess.run(
                [*command, str(look)], cwd=root,
                env={**environment, "FAKE_LIBRARY_NAME": "/build/target/release/deps/libflectar_mail.dylib"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("is not named", result.stderr)

    def test_macos_disk_image_waits_while_it_is_in_use(self):
        # Run the real script with a stand-in hdiutil that fails with the
        # messages planned for each command, then works.
        busy = "hdiutil: create failed - Resource busy"
        locked = (
            'hdiutil: verify: unable to recognize "Mail.dmg" as a disk image. (Resource temporarily unavailable)\n'
            "hdiutil: verify failed - Resource temporarily unavailable"
        )
        broken = "hdiutil: verify failed - image not recognized"
        full = "hdiutil: create failed - No space left on device"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tools = root / "bin"
            tools.mkdir()
            calls = root / "calls"
            plan = root / "plan.json"
            (tools / "ditto").write_text('#!/usr/bin/env bash\ncp -R "$1" "$2"\n')
            (tools / "sleep").write_text(f'#!/usr/bin/env bash\necho "sleep $*" >> {str(calls)!r}\n')
            (tools / "hdiutil").write_text(
                "#!/usr/bin/env python3\n"
                "import json, pathlib, sys\n"
                f"calls, plan = pathlib.Path({str(calls)!r}), pathlib.Path({str(plan)!r})\n"
                "with calls.open('a') as log:\n"
                "    log.write(sys.argv[1] + '\\n')\n"
                "failures = json.loads(plan.read_text())\n"
                "if failures.get(sys.argv[1]):\n"
                "    message = failures[sys.argv[1]].pop(0)\n"
                "    plan.write_text(json.dumps(failures))\n"
                "    print(message, file=sys.stderr)\n"
                "    sys.exit(7)\n"
                "if sys.argv[1] == 'create':\n"
                "    assert sys.argv[sys.argv.index('-format') + 1] == 'ULMO', sys.argv\n"
                "    pathlib.Path(sys.argv[-1]).write_bytes(b'disk image')\n"
            )
            for tool in tools.iterdir():
                tool.chmod(0o755)
            app = root / "Flectar Mail.app"
            app.mkdir()

            def run(**failures):
                calls.write_text("")
                plan.write_text(json.dumps(failures))
                result = subprocess.run(
                    ["bash", str(SCRIPTS / "macos-disk-image.sh"), str(app), str(root / "Mail.dmg")],
                    env={**os.environ, "PATH": f"{tools}:{os.environ['PATH']}"}, capture_output=True, text=True,
                )
                return result, calls.read_text().splitlines()

            again = ["sleep 3"]
            with self.subTest("in use at first"):
                result, log = run(create=[busy], verify=[locked, locked])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, ["create", *again, "create", "verify", *again, "verify", *again, "verify"])
                self.assertIn(busy, result.stderr)
                self.assertIn(locked, result.stderr)
                self.assertEqual(result.stderr.count("Trying hdiutil create again"), 1)
                self.assertEqual(result.stderr.count("Trying hdiutil verify again"), 2)
            for command, message, before in (("create", busy, []), ("verify", locked, ["create"])):
                with self.subTest("in use for good", command=command):
                    result, log = run(**{command: [message] * 50})
                    self.assertEqual(result.returncode, 7)
                    self.assertEqual(log, [*before, *[command, *again] * 9, command])
            # Another error ends it at once, also after a wait.
            for command, message, error, before in (
                ("create", busy, full, []), ("verify", locked, broken, ["create"]),
            ):
                with self.subTest("another error", command=command):
                    result, log = run(**{command: [error]})
                    self.assertEqual((result.returncode, log), (7, [*before, command]))
                    self.assertNotIn("again", result.stderr)
                    result, log = run(**{command: [message, error]})
                    self.assertEqual((result.returncode, log), (7, [*before, command, *again, command]))
                    self.assertIn(error, result.stderr)

    def test_macos_notarization_waits_for_apple(self):
        # Run the real script with stand-ins for the Mac's tools and for the
        # scripts it calls. FAKE_ANSWERS plans what a tool prints and how it
        # exits, call by call; after that, and without a plan, all goes well.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            tools = root / "bin"
            scripts.mkdir()
            tools.mkdir()
            calls = root / "calls"
            answers = root / "answers.json"
            for name in ("sign-macos-release.sh", "retry-apple-service.sh"):
                shutil.copyfile(SCRIPTS / name, scripts / name)
            (scripts / "macos-signing-keychain.sh").write_text('if [[ "$1" == import ]]; then echo "ABC TEAM123456"; fi\n')
            (scripts / "sign-macos-app.sh").write_text("")
            (scripts / "check-macos-app-zip.py").write_text("")
            (scripts / "macos-disk-image.sh").write_text('echo image > "$2"\n')
            (tools / "ditto").write_text(
                '#!/usr/bin/env bash\n'
                'if [[ "$1" == -c ]]; then echo zip > "${@: -1}"; else mkdir -p "${@: -1}/Flectar Mail.app"; fi\n'
            )
            # Signs only the disk image here, and `codesign --verify` is not planned.
            (tools / "codesign").write_text('#!/usr/bin/env bash\n[[ "$1" == --verify ]] || xcrun codesign sign "${@: -1}"\n')
            (tools / "sleep").write_text(f'#!/usr/bin/env bash\necho "sleep $*" >> {str(calls)!r}\n')
            (tools / "xcrun").write_text(
                "#!/usr/bin/env python3\n"
                "import json, pathlib, sys, time\n"
                f"calls, answers = pathlib.Path({str(calls)!r}), pathlib.Path({str(answers)!r})\n"
                "action, subject = sys.argv[2:4]\n"
                "if action == 'log':\n"
                "    pathlib.Path(sys.argv[-1]).write_text('{}')\n"
                "if action in ('submit', 'wait', 'staple', 'validate', 'sign'):\n"
                "    with calls.open('a') as log:\n"
                "        log.write(f'{action} {pathlib.Path(subject).name}\\n')\n"
                "    if action == 'wait':\n"
                "        # An hour, however long the upload took.\n"
                "        assert 3598 <= int(sys.argv[sys.argv.index('--timeout') + 1].removesuffix('s')) <= 3600\n"
                "    plan = json.loads(answers.read_text())\n"
                "    done = {'submit': {'id': 'id-' + pathlib.Path(subject).suffix[1:]}, 'wait': {'status': 'Accepted'}}\n"
                "    output, code, *error = plan[action].pop(0) if plan.get(action) else (json.dumps(done.get(action, '')), 0)\n"
                "    answers.write_text(json.dumps(plan))\n"
                "    if output == 'crawl':\n"
                "        time.sleep(60)\n"
                "    print(output)\n"
                "    print(*error, file=sys.stderr)\n"
                "    sys.exit(code)\n"
            )
            (tools / "spctl").write_text(
                "#!/usr/bin/env bash\n"
                'if [[ -n "${FAKE_REFUSAL:-}" ]]; then echo "$FAKE_REFUSAL" >&2; exit 3; fi\n'
                'echo "accepted source=Notarized Developer ID" >&2\n'
            )
            for tool in tools.iterdir():
                tool.chmod(0o755)

            def run(refusal="", **plan):
                calls.write_text("")
                answers.write_text(json.dumps(plan))
                result = subprocess.run(
                    ["bash", str(scripts / "sign-macos-release.sh"), "app.zip", str(root / "out"), "arm64"],
                    env={
                        **os.environ, "PATH": f"{tools}:{os.environ['PATH']}", "FAKE_REFUSAL": refusal,
                        "FLECTAR_MACOS_THROWAWAY_IDENTITY": "", "FLECTAR_MACOS_TEAM_ID": "TEAM123456",
                        "FLECTAR_MACOS_NOTARY_KEY_ID": "key", "FLECTAR_MACOS_NOTARY_ISSUER_ID": "issuer",
                        "FLECTAR_MACOS_NOTARY_KEY_BASE64": "a2V5",
                    },
                    capture_output=True, text=True,
                )
                return result, calls.read_text().splitlines()

            first = ["submit notarize.zip", "wait id-zip"]
            sign = "sign flectar-mail-macos-arm64.dmg"
            check_app = "validate Flectar Mail.app"
            check_image = "validate flectar-mail-macos-arm64.dmg"
            second = [check_app, sign, "submit flectar-mail-macos-arm64.dmg", "wait id-dmg"]
            image = "staple flectar-mail-macos-arm64.dmg"
            app = "staple Flectar Mail.app"
            checks = [check_app, check_image]
            with self.subTest("accepted at once"):
                result, log = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [*first, app, *second, image, *checks])
            with self.subTest("a late ticket"):
                result, log = run(staple=[["", 65], ["", 68], ["", 73], ["", 0], ["", 65]])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    *first, app, "sleep 15", app, "sleep 30", app, "sleep 60", app,
                    *second, image, "sleep 15", image, *checks,
                ])
                self.assertEqual(result.stderr.count("Could not staple"), 4)
            with self.subTest("a ticket that never comes"):
                result, log = run(staple=[["", 65]] * 20)
                self.assertEqual(result.returncode, 65)
                self.assertEqual(log, [
                    *first, app, *(line for wait in (15, 30, 60, 120, 240) for line in (f"sleep {wait}", app)),
                ])
                self.assertIn("its ticket could not be stapled", result.stderr)
            with self.subTest("a dropped connection"):
                result, log = run(wait=[["", 1], ["", 1]])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    *first, "sleep 30", "wait id-zip", "sleep 30", "wait id-zip", app, *second, image, *checks,
                ])
            no_timestamp = ["Mail.dmg: The timestamp service is not available.", 1]
            offline = ["CloudKit's response is inconsistent with expections: (null)\nThe validate action failed! Error 68.", 68]
            with self.subTest("a dropped connection while signing and checking"):
                result, log = run(sign=[no_timestamp], validate=[offline, ["", 0], ["", 0], offline, offline])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    *first, app, check_app, "sleep 15", check_app, sign, "sleep 15", *second[1:], image,
                    check_app, check_image, "sleep 15", check_image, "sleep 30", check_image,
                ])
                self.assertIn(no_timestamp[0], result.stderr)
                self.assertIn(offline[0], result.stderr)
            with self.subTest("another signing error"):
                result, log = run(sign=[["Mail.dmg: no identity found", 1]])
                self.assertEqual((result.returncode, log), (1, [*first, app, check_app, sign]))
                self.assertIn("no identity found", result.stderr)
            for before, after in ((0, [check_app]), (1, [*second, image, *checks[:1]]), (2, [*second, image, *checks])):
                with self.subTest("a missing ticket", before=before):
                    missing = ["The app does not have a ticket stapled to it.", 65]
                    result, log = run(validate=[*[["", 0]] * before, missing])
                    self.assertEqual((result.returncode, log), (65, [*first, app, *after]))
                    self.assertIn(missing[0], result.stderr)
            with self.subTest("a connection that stays down"):
                result, log = run(wait=[["", 1]] * 50)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(log, [*first, *["sleep 30", "wait id-zip"] * 9])
                self.assertIn("Apple goes on with submission id-zip", result.stderr)
            for answer in (["", 124], ['{"status": "In Progress"}', 0]):
                with self.subTest("a submission Apple holds", answer=answer):
                    result, log = run(wait=[answer])
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(log, first)
                    self.assertIn("Apple has not finished with submission id-zip", result.stderr)
                    self.assertNotIn("failed:", result.stderr)
            with self.subTest("invalid"):
                result, log = run(wait=[['{"status": "Invalid"}', 0]])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(log, first)
                self.assertIn("Submission id-zip: Invalid", result.stdout)
                self.assertIn("Notarization of notarize.zip failed", result.stderr)
            # What notarytool printed on a Mac with the connection cut before
            # the first request, during the upload, and when Apple was busy.
            lost = (
                'Error: HTTPError(statusCode: nil, error: Error Domain=NSURLErrorDomain Code=-1005 '
                '"The network connection was lost.")'
            )
            broken = "Error: abortedUpload(resumeRequest: ..., error: HTTPClientError.deadlineExceeded)"
            busy = "Error: HTTP status code: 500. Please try again at a later time."
            with self.subTest("a dropped upload"):
                # A crash prints nothing.
                result, log = run(submit=[["", 1, lost], ["", 1, broken], ["", 138], ["", 1, busy]])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    *(line for wait in (15, 30, 60, 120) for line in (first[0], f"sleep {wait}")),
                    *first, app, *second, image, *checks,
                ])
                for error in (lost, broken, busy):
                    self.assertIn(error, result.stderr)
            with self.subTest("a dropped upload of the disk image"):
                done = ['{"id": "id-zip"}', 0]
                result, log = run(submit=[done, ["", 1, lost]])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    *first, app, *second[:3], "sleep 15", *second[2:], image, *checks,
                ])
            with self.subTest("an upload that never works"):
                result, log = run(submit=[["", 1, lost]] * 20)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(log, [
                    first[0], *(line for wait in (15, 30, 60, 120, 240) for line in (f"sleep {wait}", first[0])),
                ])
                self.assertEqual(result.stderr.count(lost), 6)
                self.assertIn("Could not submit notarize.zip", result.stderr)
            script = scripts / "sign-macos-release.sh"
            text = script.read_text()
            minutes = dict(re.findall(r"^(notary_minutes|upload_minutes)=(\d+)$", text, re.M))
            with self.subTest("the limits fit into the job's"):
                for workflow, job in (("native-platforms", "macos-release"), ("macos-signing", "real-identity")):
                    steps = (SCRIPTS.parent / f".github/workflows/{workflow}.yml").read_text()
                    steps = re.search(rf"^  {job}:\n(?:(?:    .*)?\n)+", steps, re.M)[0]
                    limit = int(re.search(r"^    timeout-minutes: (\d+)$", steps, re.M)[1])
                    self.assertLessEqual(2 * sum(map(int, minutes.values())) + 25, limit, job)
            with self.subTest("an upload that crawls"):
                self.assertIn("\nupload_try_seconds=300\n", text)
                script.write_text(text.replace("upload_try_seconds=300", "upload_try_seconds=2"))
                result, log = run(submit=[["crawl", 0], ["crawl", 0]])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log[:6], [first[0], "sleep 15", first[0], "sleep 30", *first])
                self.assertEqual(result.stderr.count("The upload of notarize.zip failed (exit 142)"), 2)
            with self.subTest("uploads that take too long together"):
                script.write_text(re.sub(r"^upload_minutes=\d+$", "upload_minutes=1", text, flags=re.M))
                result, log = run(submit=[["", 1, lost]] * 20)
                self.assertEqual((result.returncode, log), (1, [first[0], "sleep 15", first[0]]))
                self.assertIn("Could not submit notarize.zip", result.stderr)
                self.assertNotIn("Apple has not finished", result.stderr)
            script.write_text(text)
            for error, code in (
                ("Error: HTTP status code: 401. Unauthenticated. Ensure that all authentication arguments are correct.", 1),
                ("Error: HTTP status code: 403. A required agreement is missing or has expired.", 1),
                ('Error: forbidden(statusCode: Optional(403), jsonData: Optional(["statusCode": 403]))', 1),
                ("Error: invalidP8", 1),
                ("Error: notarize.zip must be a zip archive (.zip)", 64),
            ):
                for before in ([], [["", 1, lost]]):
                    with self.subTest("a refused upload", error=error, before=before):
                        result, log = run(submit=[*before, ["", code, error]])
                        self.assertEqual(result.returncode, 1)
                        self.assertEqual(log, [*([first[0], "sleep 15"] if before else []), first[0]])
                        self.assertIn(error, result.stderr)
                        self.assertIn("Could not submit notarize.zip", result.stderr)
            with self.subTest("Apple asks for patience"):
                result, log = run(submit=[["", 1, "Error: unknownError(statusCode: Optional(429), strData: nil)"]])
                self.assertEqual((result.returncode, log[:3]), (0, [first[0], "sleep 15", first[0]]))
            with self.subTest("refused by Gatekeeper"):
                result, log = run(refusal="rejected source=Unnotarized Developer ID")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("rejected source=Unnotarized Developer ID", result.stdout)
                self.assertIn("Gatekeeper does not accept", result.stderr)

    def test_macos_signing_waits_for_a_timestamp(self):
        # Run the real script with stand-ins for the Mac's tools. The stand-in
        # codesign fails with the messages planned for each name, then signs.
        lost = "The timestamp service is not available."
        missing = "A timestamp was expected but was not found."
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            tools = root / "bin"
            scripts.mkdir()
            tools.mkdir()
            calls = root / "calls"
            plan = root / "plan.json"
            shutil.copyfile(SCRIPTS / "retry-apple-service.sh", scripts / "retry-apple-service.sh")
            script = (SCRIPTS / "sign-macos-app.sh").read_text()
            self.assertIn("/usr/libexec/PlistBuddy", script)
            (scripts / "sign-macos-app.sh").write_text(script.replace("/usr/libexec/PlistBuddy", "PlistBuddy"))
            (tools / "PlistBuddy").write_text("#!/usr/bin/env bash\necho flectar-mail\n")
            (tools / "file").write_text('#!/usr/bin/env bash\necho "Mach-O 64-bit executable arm64"\n')
            (tools / "sleep").write_text(f'#!/usr/bin/env bash\necho "sleep $*" >> {str(calls)!r}\n')
            (tools / "codesign").write_text(
                "#!/usr/bin/env python3\n"
                "import json, pathlib, sys\n"
                f"calls, plan = pathlib.Path({str(calls)!r}), pathlib.Path({str(plan)!r})\n"
                "name = pathlib.Path(sys.argv[-1]).name\n"
                "if '--display' in sys.argv:\n"
                "    print('flags=0x10000(runtime)\\nTimestamp=now\\nTeamIdentifier=TEAM123456', file=sys.stderr)\n"
                "if '--sign' in sys.argv:\n"
                "    assert '--force' in sys.argv and '--timestamp' in sys.argv\n"
                "    with calls.open('a') as log:\n"
                "        log.write(name + '\\n')\n"
                "    failures = json.loads(plan.read_text())\n"
                "    if failures.get(name):\n"
                "        print(f'{name}: {failures[name].pop(0)}', file=sys.stderr)\n"
                "        plan.write_text(json.dumps(failures))\n"
                "        sys.exit(1)\n"
            )
            for tool in tools.iterdir():
                tool.chmod(0o755)
            app = root / "Flectar Mail.app"
            for name in ("MacOS/flectar-mail", "Frameworks/libpdfium.dylib"):
                (app / "Contents" / name).parent.mkdir(parents=True)
                (app / "Contents" / name).write_bytes(b"code")

            def run(**failures):
                calls.write_text("")
                plan.write_text(json.dumps({{"library": library, "app": app.name}[k]: v for k, v in failures.items()}))
                result = subprocess.run(
                    ["bash", str(scripts / "sign-macos-app.sh"), str(app), "ABC", "TEAM123456"],
                    env={**os.environ, "PATH": f"{tools}:{os.environ['PATH']}"}, capture_output=True, text=True,
                )
                return result, calls.read_text().splitlines()

            library = "libpdfium.dylib"
            with self.subTest("signed at once"):
                result, log = run()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [library, app.name])
            with self.subTest("a dropped connection"):
                result, log = run(library=[lost, missing], app=[lost])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(log, [
                    library, "sleep 15", library, "sleep 30", library, app.name, "sleep 15", app.name,
                ])
                self.assertIn(f"{library}: {lost}", result.stderr)
                self.assertIn(f"{library}: {missing}", result.stderr)
            with self.subTest("a connection that stays down"):
                result, log = run(library=[lost] * 20)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(log, [
                    library, *(line for wait in (15, 30, 60, 120, 240) for line in (f"sleep {wait}", library)),
                ])
            for before in ([], [lost]):
                with self.subTest("another error", before=before):
                    result, log = run(library=[*before, "no identity found"])
                    self.assertEqual(result.returncode, 1)
                    self.assertEqual(log, [*([library, "sleep 15"] if before else []), library])
                    self.assertIn("no identity found", result.stderr)

    def test_macos_app_quarantines_the_files_it_creates(self):
        # Gatekeeper only checks files that carry the quarantine attribute, so
        # macOS has to quarantine what the app saves: attachments, files from
        # the server and exports. Read the plist as package-macos.sh writes it.
        template = (SCRIPTS.parent / "platform/macos/Info.plist.in").read_text()
        info = plistlib.loads(template.replace("@VERSION@", "0.1.0").encode())
        self.assertIs(info.get("LSFileQuarantineEnabled"), True)

    @staticmethod
    def write_ios_ipa(path, version, **changes):
        """A minimal IPA of `version`, as scripts/package-ios.sh stamps it."""
        info = {
            "CFBundleExecutable": "FlectarMail",
            "CFBundleIdentifier": "com.flectar.mail",
            "CFBundleShortVersionString": version.split("-")[0],
            "CFBundleVersion": str(android_version_code(version)),
            "MinimumOSVersion": "17.0",
            "NSLocalNetworkUsageDescription": "Flectar Mail connects to mail servers on your local network.",
            "UILaunchScreen": {},
            **changes,
        }
        path.parent.mkdir(parents=True, exist_ok=True)
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("Payload/FlectarMail.app/Info.plist", plistlib.dumps(info, fmt=plistlib.FMT_BINARY))
            # A framework's Info.plist is not the app's.
            archive.writestr(
                "Payload/FlectarMail.app/Frameworks/PDFium.framework/Info.plist",
                plistlib.dumps({"CFBundleIdentifier": "org.pdfium"}),
            )
        return path

    def test_ios_source_describes_the_release_ipa(self):
        with tempfile.TemporaryDirectory() as directory:
            ipa = self.write_ios_ipa(Path(directory) / "app.ipa", "0.1.0-beta.1")
            document = ios_release.source(ipa, "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            app = document["apps"][0]
            self.assertEqual(app["versions"], [{
                "version": "0.1.0",
                "buildVersion": str(android_version_code("0.1.0-beta.1")),
                "marketingVersion": "0.1.0-beta.1",
                "date": "2026-11-20T10:00:00Z",
                "localizedDescription": "Release notes: https://github.com/flectar/mail/releases/tag/v0.1.0-beta.1",
                "downloadURL": "https://github.com/flectar/mail/releases/download/v0.1.0-beta.1/flectar-mail-0.1.0-beta.1-ios-arm64.ipa",
                "size": ipa.stat().st_size,
                "sha256": hashlib.sha256(ipa.read_bytes()).hexdigest(),
                "minOSVersion": "17.0",
            }])
            self.assertEqual(app["bundleIdentifier"], "com.flectar.mail")
            # The address people add once; the latest release always has it.
            self.assertEqual(
                document["sourceURL"],
                "https://github.com/flectar/mail/releases/latest/download/flectar-mail-altstore-source.json",
            )
            # AltStore and SideStore refuse apps that ask for a permission
            # their source does not list.
            self.assertEqual(app["appPermissions"], {
                "entitlements": [],
                "privacy": {"NSLocalNetworkUsageDescription": "Flectar Mail connects to mail servers on your local network."},
            })
            # Releases that predate version lists read the newest version here.
            latest = app["versions"][0]
            for key, field in (("version", "version"), ("versionDate", "date"), ("downloadURL", "downloadURL"), ("size", "size")):
                self.assertEqual(app[key], latest[field])
            # Images come from the release's tag, and exist there.
            prefix = "https://raw.githubusercontent.com/flectar/mail/v0.1.0-beta.1/"
            shots = [shot for device in app["screenshots"].values() for shot in device]
            self.assertTrue(app["screenshots"]["ipad"])
            for address in (document["iconURL"], app["iconURL"], *(shot["imageURL"] for shot in shots), *app["screenshotURLs"]):
                self.assertTrue(address.startswith(prefix), address)
                self.assertTrue((SCRIPTS.parent / address.removeprefix(prefix)).is_file(), address)
            for shot in shots:
                self.assertGreater(shot["width"], 0)
                self.assertGreater(shot["height"], 0)

            # The IPA must belong to the release it is published with.
            for change in ({"CFBundleVersion": "1"}, {"CFBundleShortVersionString": "0.2.0"}, {"CFBundleIdentifier": "com.example"}):
                with self.subTest(change=change):
                    self.write_ios_ipa(ipa, "0.1.0-beta.1", **change)
                    with self.assertRaises(ValueError):
                        ios_release.source(ipa, "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")

    def test_staging_and_checksums(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "assets"
            source.mkdir()
            # Workflow artifacts unpack into folders named after the artifact.
            names = (
                "flectar-mail-linux-x64/appimage/flectar-mail.AppImage",
                "flectar-mail-linux-x64/deb/flectar-mail_0.1.0~beta.1_amd64.deb",
                "flectar-mail-linux-arm64/appimage/flectar-mail.AppImage",
                "flectar-mail-linux-arm64/deb/flectar-mail_0.1.0~beta.1_arm64.deb",
                "flectar-mail-rpm-x64/flectar-mail.rpm",
                "flectar-mail-rpm-arm64/flectar-mail.rpm",
                "flectar-mail-flatpak-x64/flectar-mail.flatpak",
                "flectar-mail-flatpak-arm64/flectar-mail.flatpak",
                "flectar-mail-windows-x64/flectar-mail-windows-x64.zip",
                "flectar-mail-windows-x64/flectar-mail-windows-x64-setup.exe",
                "flectar-mail-windows-arm64/flectar-mail-windows-arm64.zip",
                "flectar-mail-windows-arm64/flectar-mail-windows-arm64-setup.exe",
                "flectar-mail-macos-arm64/flectar-mail-macos-arm64.zip",
                "flectar-mail-macos-arm64/flectar-mail-macos-arm64.dmg",
                "flectar-mail-macos-x64/flectar-mail-macos-x64.zip",
                "flectar-mail-macos-x64/flectar-mail-macos-x64.dmg",
                "flectar-mail-ios-arm64/flectar-mail-ios-arm64.ipa",
                "flectar-mail-android-signed-arm64/flectar-mail.apk",
            )
            for name in names:
                path = source / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
            ipa = self.write_ios_ipa(source / "flectar-mail-ios-arm64/flectar-mail-ios-arm64.ipa", "0.1.0-beta.1")
            (source / "flectar-mail-linux-x64/startup-benchmark/benchmark.json").parent.mkdir()
            (source / "flectar-mail-linux-x64/startup-benchmark/benchmark.json").write_text("{}")
            dist = root / "dist"
            # Every release needs both signing records, even if a job
            # left the original ad-hoc build under the expected file name.
            records = [source / f"flectar-mail-macos-{arch}/macos-signing.txt" for arch in ("arm64", "x64")]
            for values in (("ad-hoc", "ad-hoc"), ("developer-id", "ad-hoc"), ("ad-hoc", "developer-id"),
                           ("throwaway", "throwaway"), (None, "developer-id"), ("developer-id", None)):
                with self.subTest(records=values):
                    for record, value in zip(records, values, strict=True):
                        if value is None:
                            record.unlink(missing_ok=True)
                        else:
                            record.write_text(value + "\n")
                    with self.assertRaisesRegex(ValueError, "Developer ID"):
                        prepare(source, dist, "0.1.0-beta.1", "example/mail", "2026-11-20T10:00:00Z")
                    self.assertFalse(dist.exists())
            for record in records:
                record.write_text("developer-id\n")
            prepare(source, dist, "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            self.assertEqual(len(list(dist.iterdir())), 20)
            self.assertTrue((dist / "flectar-mail-0.1.0-beta.1-android-arm64.apk").is_file())
            self.assertEqual((dist / ios_release.ipa_name("0.1.0-beta.1")).read_bytes(), ipa.read_bytes())
            # The AltStore source describes the staged IPA and is checksummed
            # like every other download.
            altstore = json.loads((dist / ios_release.SOURCE_NAME).read_text(encoding="utf-8"))
            self.assertEqual(altstore["apps"][0]["versions"][0]["sha256"], hashlib.sha256(ipa.read_bytes()).hexdigest())
            self.assertIn(f"  {ios_release.SOURCE_NAME}\n", (dist / "SHA256SUMS").read_text())
            # Each download comes from its own architecture's artifact.
            for download, name in (
                ("flectar-mail-0.1.0-beta.1-linux-x64.AppImage", names[0]),
                ("flectar-mail-0.1.0-beta.1-linux-x64.deb", names[1]),
                ("flectar-mail-0.1.0-beta.1-linux-arm64.AppImage", names[2]),
                ("flectar-mail-0.1.0-beta.1-linux-arm64.deb", names[3]),
                ("flectar-mail-0.1.0-beta.1-linux-x64.rpm", names[4]),
                ("flectar-mail-0.1.0-beta.1-linux-arm64.rpm", names[5]),
                ("flectar-mail-0.1.0-beta.1-linux-x64.flatpak", names[6]),
                ("flectar-mail-0.1.0-beta.1-linux-arm64.flatpak", names[7]),
                ("flectar-mail-0.1.0-beta.1-windows-arm64.zip", names[10]),
                ("flectar-mail-0.1.0-beta.1-windows-arm64-setup.exe", names[11]),
            ):
                self.assertEqual((dist / download).read_bytes(), name.encode())
            for path in dist.iterdir():
                self.assertRegex(path.name, r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
            result = subprocess.run(
                ["sha256sum", "--check", "SHA256SUMS"], cwd=dist,
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            missing = source / names[-1]
            missing.unlink()
            with self.assertRaises(ValueError):
                prepare(source, root / "missing", "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            self.assertFalse((root / "missing").exists())
            missing.write_bytes(b"")
            with self.assertRaises(ValueError):
                prepare(source, root / "empty", "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            missing.write_bytes(b"apk")
            (missing.parent / "copy").mkdir()
            (missing.parent / "copy" / missing.name).write_bytes(b"duplicate")
            with self.assertRaises(ValueError):
                prepare(source, root / "duplicate", "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            shutil.rmtree(missing.parent / "copy")

            # A package in another architecture's artifact does not count.
            arm_rpm = source / "flectar-mail-rpm-arm64/flectar-mail.rpm"
            arm_rpm.rename(source / "flectar-mail-rpm-x64/arm64.rpm")
            with self.assertRaisesRegex(ValueError, "flectar-mail-rpm-arm64/flectar-mail.rpm"):
                prepare(source, root / "wrong-artifact", "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            (source / "flectar-mail-rpm-x64/arm64.rpm").rename(arm_rpm)

            # An IPA built for another version stops the release before
            # anything is staged.
            self.write_ios_ipa(ipa, "0.1.0-beta.2")
            with self.assertRaisesRegex(ValueError, "CFBundleVersion"):
                prepare(source, root / "other-ipa", "0.1.0-beta.1", "flectar/mail", "2026-11-20T10:00:00Z")
            self.assertFalse((root / "other-ipa").exists())

            # Stable releases also require exactly one signed Android APK.
            for artifact, arch in (("flectar-mail-linux-x64", "amd64"), ("flectar-mail-linux-arm64", "arm64")):
                folder = source / artifact / "deb"
                (folder / f"flectar-mail_0.1.0~beta.1_{arch}.deb").rename(folder / f"flectar-mail_0.1.0_{arch}.deb")
            self.write_ios_ipa(source / "flectar-mail-ios-arm64/flectar-mail-ios-arm64.ipa", "0.1.0")
            stable_dist = root / "stable"
            prepare(source, stable_dist, "0.1.0", "flectar/mail", "2026-11-20T10:00:00Z")
            self.assertEqual(len(list(stable_dist.iterdir())), 20)
            self.assertTrue((stable_dist / "flectar-mail-0.1.0-linux-x64.deb").is_file())
            self.assertTrue((stable_dist / "flectar-mail-0.1.0-linux-arm64.deb").is_file())
            self.assertTrue((stable_dist / "flectar-mail-0.1.0-android-arm64.apk").is_file())
            missing.unlink()
            with self.assertRaises(ValueError):
                prepare(source, root / "missing-stable", "0.1.0", "flectar/mail", "2026-11-20T10:00:00Z")

    def test_notes_distinguish_android_preview(self):
        for version in ("0.1.0-beta.1", "0.1.0"):
            self.assertIn("previews and stable releases share one signing", release_assets.release_notes(version))
        notes = release_assets.release_notes("0.1.0-beta.1")
        self.assertIn("does not receive Flathub updates", notes)
        self.assertIn("build-provenance attestations", notes)
        self.assertIn("Apple silicon and Intel", notes)
        self.assertIn("Linux and Windows on x64 and arm64", notes)
        self.assertIn("-linux-arm64.rpm", notes)
        self.assertIn("sudo apt install ./flectar-mail-0.1.0-beta.1-linux-x64.deb", notes)
        self.assertIn("Sideload it with AltStore", notes)
        self.assertIn(ios_release.source_address("flectar/mail"), notes)
        self.assertIn("macOS downloads are signed with a Developer ID and notarized by Apple", notes)
        self.assertIn("macOS requires version 14 or later", notes)

    def test_tag_requires_the_team_before_checkout_and_every_signing_setting(self):
        workflow = (SCRIPTS.parent / ".github/workflows/native-platforms.yml").read_text()
        preflight = workflow.split("\n  metadata:\n", 1)[1].split("      - uses: actions/checkout@", 1)[0]
        self.assertIn("if: github.ref_type == 'tag' && vars.FLECTAR_MACOS_TEAM_ID == ''", preflight)
        self.assertIn("          exit 1\n", preflight)

        # Run the signing step itself, with a stub for the only command
        # that touches signing material. A dispatch on main can still test
        # the ad-hoc builds when nothing is configured.
        step = workflow.split("\n  macos-release:\n", 1)[1].split("        id: sign\n", 1)[1]
        env, script = step.split("        run: |\n", 1)
        script = script.split("\n\n", 1)[0].replace("${{ matrix.architecture }}", "arm64")
        names = re.findall(r"^          (FLECTAR_MACOS_\w+):", env, re.MULTILINE)
        self.assertEqual(len(names), 6)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "scripts/sign-macos-release.sh").write_text("echo called > signed\n")
            output = root / "output"
            signed = root / "signed"
            for ref in ("tag", "branch"):
                for missing in ([], names, *([name] for name in names)):
                    with self.subTest(ref=ref, missing=missing):
                        signed.unlink(missing_ok=True)
                        output.write_text("")
                        settings = {name: "" if name in missing else "configured" for name in names}
                        result = subprocess.run(
                            ["bash", "-ec", script], cwd=root, text=True, capture_output=True,
                            env={"PATH": os.environ["PATH"], "GITHUB_OUTPUT": str(output),
                                 "GITHUB_REF_TYPE": ref, **settings},
                        )
                        fallback = ref == "branch" and missing == names
                        self.assertEqual(result.returncode, 0 if not missing or fallback else 1, result.stderr)
                        self.assertEqual(signed.exists(), not missing)
                        self.assertEqual(output.read_text(), "signed=false\n" if fallback else
                                         "" if missing else "signed=true\n")
                        if result.returncode:
                            for name in missing:
                                self.assertIn(name, result.stdout)
                            self.assertNotIn("configured", result.stdout)

    def test_metadata_rejects_stale_android_lockfile(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "platform/android").mkdir(parents=True)
            (root / "Cargo.toml").write_text('[package]\nversion = "0.2.0-beta.1"\n')
            lock = '[[package]]\nname = "flectar-mail"\nversion = "0.2.0-beta.1"\n'
            (root / "Cargo.lock").write_text(lock)
            android_lock = root / "platform/android/Cargo.lock"
            android_lock.write_text(lock.replace("0.2.0-beta.1", "0.1.0"))
            command = [sys.executable, str(SCRIPTS / "release-metadata.py"), "--tag", "v0.2.0-beta.1"]
            result = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("platform/android/Cargo.lock", result.stderr)
            android_lock.write_text(lock)
            # A tag must head the AppStream release history, which keeps its date.
            metainfo = root / "resources/com.flectar.mail.metainfo.xml"
            metainfo.parent.mkdir()
            listing = '<component><releases>{}<release version="0.1.0" date="2026-01-01"/></releases></component>'
            for releases in ("", '<release version="0.2.0-alpha.1" date="2026-02-01"/>'):
                metainfo.write_text(listing.format(releases))
                result = subprocess.run(command, cwd=root, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Add a 0.2.0-beta.1 release", result.stderr)
            metainfo.write_text(listing.format('<release version="0.2.0-beta.1" date="2026-03-01"/>'))
            # The tagged commit must also be on main.
            git(root, "init", "--quiet", "--initial-branch=main")
            git(root, "add", ".")
            git(root, "commit", "--quiet", "--message=release")
            git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
            result = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("prerelease=true", result.stdout)
            git(root, "commit", "--quiet", "--allow-empty", "--message=off main")
            result = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("not on main", result.stderr)

    def publish(self, *, tag="v0.1.0-beta.1", existing="missing", fail_upload=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "dist").mkdir()
            (root / "dist" / "package.zip").write_bytes(b"package")
            (root / "release-notes.md").write_text("Notes")
            gh = root / "gh"
            gh.write_text('''#!/usr/bin/env python3
import json, os, sys
with open("calls.jsonl", "a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\\n")
command = sys.argv[2]
if command == "view":
    existing = os.environ["EXISTING"]
    if existing == "missing":
        sys.exit(1)
    print(existing)
if command == "upload" and os.environ["FAIL_UPLOAD"] == "true":
    sys.exit(1)
''')
            gh.chmod(0o755)
            result = subprocess.run(
                ["bash", str(SCRIPTS / "publish-release.sh")], cwd=root,
                env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}",
                     "GITHUB_REF_NAME": tag, "EXISTING": existing,
                     "FAIL_UPLOAD": str(fail_upload).lower()},
                capture_output=True, text=True,
            )
            calls = [json.loads(line) for line in (root / "calls.jsonl").read_text().splitlines()]
            return result, calls

    def test_previews_and_stable_releases_publish_as_the_latest(self):
        # The latest-download links, such as the AltStore source's address,
        # must reach every new release.
        for tag in ("v0.1.0-beta.1", "v0.1.0"):
            with self.subTest(tag=tag):
                result, calls = self.publish(tag=tag)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([c[1] for c in calls], ["view", "create", "upload", "edit"])
                self.assertIn("--draft", calls[1])
                self.assertFalse(any(argument.startswith("--prerelease") for argument in calls[1]))
                self.assertIn("--prerelease=false", calls[-1])
                self.assertIn("--latest=true", calls[-1])
                self.assertIn("--draft=false", calls[-1])

    def test_failed_upload_does_not_publish(self):
        result, calls = self.publish(fail_upload=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("edit", [c[1] for c in calls])

    def test_resume_draft_and_reject_published_replacement(self):
        result, calls = self.publish(existing="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([c[1] for c in calls], ["view", "upload", "edit"])
        result, calls = self.publish(existing="false")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual([c[1] for c in calls], ["view"])


if __name__ == "__main__":
    unittest.main()
