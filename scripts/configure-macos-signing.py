#!/usr/bin/env python3
"""Check the Developer ID certificate and notary API key, and optionally configure CI.

docs/macos-signing.md describes the one-time setup. Secrets go to GitHub over
stdin and are never printed, passed on a command line or saved.
"""

import argparse
import base64
import getpass
from pathlib import Path
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import apple_signing_setup as setup  # noqa: E402
from apple_signing_setup import github_json, private_file  # noqa: E402,F401  (used by the tests)

OPENSSL = setup.OPENSSL


def check_certificate(path: Path, password: str) -> dict[str, str]:
    return setup.check_certificate(path, password, "developer-id")


def check_notary_key(path: Path, key_id: str, issuer_id: str) -> None:
    setup.check_api_key(path, key_id, issuer_id)


def check_notary_access(path: Path, key_id: str, issuer_id: str) -> None:
    """Ask the notary service for its history, which needs a team key that may notarize."""
    result = subprocess.run(
        ["xcrun", "notarytool", "history", "--key", str(path), "--key-id", key_id,
         "--issuer", issuer_id, "--output-format", "json"],
        capture_output=True, text=True,
    )
    if result.returncode != 0:
        raise ValueError(
            "The notary service refused the API key. It must be a Team key with the "
            "Developer role or higher (docs/macos-signing.md).\n" + (result.stderr or result.stdout).strip()
        )


def upload(repository: str, name: str, certificate: Path, password: str, team: str,
           notary_key: Path, key_id: str, issuer_id: str) -> None:
    setup.upload(repository, name, {
        "FLECTAR_MACOS_CERTIFICATE_BASE64": base64.b64encode(certificate.read_bytes()).decode("ascii"),
        "FLECTAR_MACOS_CERTIFICATE_PASSWORD": password,
        "FLECTAR_MACOS_NOTARY_KEY_ID": key_id,
        "FLECTAR_MACOS_NOTARY_ISSUER_ID": issuer_id,
        "FLECTAR_MACOS_NOTARY_KEY_BASE64": base64.b64encode(notary_key.read_bytes()).decode("ascii"),
    }, {
        # The workflow checks the certificate against it.
        "FLECTAR_MACOS_TEAM_ID": team,
    })
    print(f"Configured the five signing secrets in {repository} / {name}, "
          f"and the repository variable FLECTAR_MACOS_TEAM_ID.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("certificate", help="Developer ID Application certificate and key, exported as .p12")
    parser.add_argument("notary_key", help="App Store Connect team API key, AuthKey_<key ID>.p8")
    parser.add_argument("--issuer-id", required=True, help="Issuer ID shown above the API keys in App Store Connect")
    parser.add_argument("--key-id", help="API key ID; read from the AuthKey_<key ID>.p8 file name when omitted")
    parser.add_argument("--upload", action="store_true", help="Store the checked files in GitHub Actions")
    parser.add_argument("--skip-notary-check", action="store_true",
                        help="Don't ask the notary service whether it accepts the key (needs Xcode tools)")
    parser.add_argument("--openssl", help="Path of the openssl program, if it is not on PATH")
    parser.add_argument("--repo", default="flectar/mail")
    parser.add_argument("--environment", default="macos-release")
    args = parser.parse_args()
    OPENSSL[:] = setup.find_openssl(args.openssl)

    certificate = private_file(args.certificate)
    notary_key = private_file(args.notary_key)
    key_id = setup.key_id_from_name(notary_key, args.key_id)
    issuer_id = args.issuer_id.strip().lower()

    password = getpass.getpass(f"Password of {certificate.name}: ")
    identity = check_certificate(certificate, password)
    print(f"Certificate: {identity['name']}, team {identity['team']}, valid until {identity['expires']}.")
    check_notary_key(notary_key, key_id, issuer_id)
    if args.skip_notary_check:
        print(f"API key {key_id}: the file is a valid key; the notary service was not asked.")
    elif shutil.which("xcrun"):
        check_notary_access(notary_key, key_id, issuer_id)
        print(f"API key {key_id}: the notary service accepts it.")
    else:
        print(f"API key {key_id}: the file is a valid key. Without Xcode's tools here, "
              "the first signing run shows whether the notary service accepts it.")

    if args.upload:
        if len(password) < 16:
            raise ValueError("Export the .p12 again with a password of at least 16 characters before uploading it.")
        upload(args.repo, args.environment, certificate, password, identity["team"], notary_key, key_id, issuer_id)
    print("Keep the .p12, its password and the .p8 in your secure backup. Apple keeps no copy of the .p8.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from error
