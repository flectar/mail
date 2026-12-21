#!/usr/bin/env python3
"""Check the App Store signing files and upload key, and optionally configure CI.

docs/ios-app-store.md describes the one-time setup: an Apple Distribution
certificate exported as .p12, the App Store Connect provisioning profile made
for it, and a team API key with the Developer role, which only uploads builds.
Secrets go to GitHub over stdin and are never printed, passed on a command
line or saved.
"""

import argparse
import base64
from datetime import datetime, timedelta, timezone
import getpass
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import apple_signing_setup as setup  # noqa: E402

BUNDLE_ID = "com.flectar.mail"
ENVIRONMENT = "app-store-release"
TEAM_VARIABLE = "FLECTAR_APP_STORE_TEAM_ID"


def profile_plist(path: Path) -> dict:
    """The property list inside a provisioning profile's CMS signature.

    The profile comes from Apple's developer website, which signs it; Xcode
    checks that signature when it uses the profile, so only the content is
    read here.
    """
    data = path.read_bytes()
    attempts = [
        [*setup.OPENSSL, "cms", "-verify", "-noverify", "-inform", "DER"],
        # LibreSSL, as on macOS, has smime but not always cms.
        [*setup.OPENSSL, "smime", "-verify", "-noverify", "-inform", "DER"],
    ]
    if shutil.which("security"):
        attempts.append(["security", "cms", "-D", "-i", "/dev/stdin"])
    for command in attempts:
        result = subprocess.run(command, input=data, capture_output=True)
        if result.returncode == 0 and result.stdout.lstrip().startswith(b"<?xml"):
            try:
                content = plistlib.loads(result.stdout)
            except plistlib.InvalidFileException:
                continue
            if isinstance(content, dict):
                return content
    raise ValueError(f"{path.name} is not a provisioning profile.")


def check_profile(path: Path, team: str, certificate_der: bytes, bundle_id: str = BUNDLE_ID) -> dict[str, str]:
    """Check that the profile is an App Store Connect profile for this app,
    this team and this certificate, and isn't about to expire."""
    content = profile_plist(path)
    entitlements = content.get("Entitlements") or {}
    problems = []
    if content.get("TeamIdentifier") != [team]:
        problems.append(f"it belongs to team {content.get('TeamIdentifier')}, not {team}")
    if entitlements.get("application-identifier") != f"{team}.{bundle_id}":
        problems.append(f"its App ID is {entitlements.get('application-identifier')!r}, "
                        f"not {team}.{bundle_id}")
    if "ProvisionedDevices" in content or content.get("ProvisionsAllDevices"):
        # Development, ad hoc and in-house profiles name devices or all of
        # them; App Store Connect profiles name none.
        problems.append("it is a development, ad hoc or in-house profile, not an App Store Connect one")
    if entitlements.get("get-task-allow"):
        problems.append("it allows debugging (get-task-allow), as only development profiles do")
    if "iOS" not in (content.get("Platform") or []):
        problems.append(f"it is for {content.get('Platform')}, not iOS")
    if certificate_der not in (content.get("DeveloperCertificates") or []):
        problems.append("it doesn't include the certificate in the .p12")
    expires = content.get("ExpirationDate")
    if not isinstance(expires, datetime):
        problems.append("it has no expiry date")
    else:
        if expires.tzinfo is None:
            expires = expires.replace(tzinfo=timezone.utc)
        if expires < datetime.now(timezone.utc) + timedelta(days=30):
            problems.append(f"it expires within 30 days ({expires:%Y-%m-%d})")
    if problems:
        raise ValueError(f"{path.name} can't sign the App Store build: " + "; ".join(problems) + ".")
    return {
        "name": str(content.get("Name", "")),
        "uuid": str(content.get("UUID", "")),
        "expires": f"{expires:%Y-%m-%d}",
    }


def upload(repository: str, name: str, certificate: Path, password: str, team: str, profile: Path,
           api_key: Path, key_id: str, issuer_id: str) -> None:
    setup.upload(repository, name, {
        "FLECTAR_APP_STORE_CERTIFICATE_BASE64": base64.b64encode(certificate.read_bytes()).decode("ascii"),
        "FLECTAR_APP_STORE_CERTIFICATE_PASSWORD": password,
        "FLECTAR_APP_STORE_PROFILE_BASE64": base64.b64encode(profile.read_bytes()).decode("ascii"),
        "FLECTAR_APP_STORE_API_KEY_ID": key_id,
        "FLECTAR_APP_STORE_API_ISSUER_ID": issuer_id,
        "FLECTAR_APP_STORE_API_KEY_BASE64": base64.b64encode(api_key.read_bytes()).decode("ascii"),
    }, {
        # The workflow checks the certificate and profile against it.
        TEAM_VARIABLE: team,
    })
    print(f"Configured the six App Store secrets in {repository} / {name}, "
          f"and the repository variable {TEAM_VARIABLE}.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("certificate", help="Apple Distribution certificate and key, exported as .p12")
    parser.add_argument("profile", help="App Store Connect provisioning profile (.mobileprovision)")
    parser.add_argument("api_key", help="App Store Connect team API key with the Developer role, AuthKey_<key ID>.p8")
    parser.add_argument("--issuer-id", required=True, help="Issuer ID shown above the API keys in App Store Connect")
    parser.add_argument("--key-id", help="API key ID; read from the AuthKey_<key ID>.p8 file name when omitted")
    parser.add_argument("--upload", action="store_true", help="Store the checked files in GitHub Actions")
    parser.add_argument("--openssl", help="Path of the openssl program, if it is not on PATH")
    parser.add_argument("--repo", default="flectar/mail")
    parser.add_argument("--environment", default=ENVIRONMENT)
    args = parser.parse_args()
    setup.OPENSSL[:] = setup.find_openssl(args.openssl)

    certificate = setup.private_file(args.certificate)
    profile = setup.private_file(args.profile)
    api_key = setup.private_file(args.api_key)
    key_id = setup.key_id_from_name(api_key, args.key_id)
    issuer_id = args.issuer_id.strip().lower()

    password = getpass.getpass(f"Password of {certificate.name}: ")
    identity = setup.check_certificate(certificate, password, "distribution")
    print(f"Certificate: {identity['name']}, team {identity['team']}, valid until {identity['expires']}.")
    details = check_profile(profile, identity["team"], identity["der"])
    print(f"Profile: {details['name']} ({details['uuid']}), App Store Connect, valid until {details['expires']}.")
    setup.check_api_key(api_key, key_id, issuer_id)
    print(f"API key {key_id}: the file is a valid key. The first upload shows whether App Store Connect "
          "accepts it.")

    if args.upload:
        if len(password) < 16:
            raise ValueError("Export the .p12 again with a password of at least 16 characters before uploading it.")
        upload(args.repo, args.environment, certificate, password, identity["team"], profile, api_key,
               key_id, issuer_id)
    print("Keep the .p12, its password, the profile and the .p8 in your secure backup. "
          "Apple keeps no copy of the .p8.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from error
