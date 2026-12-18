#!/usr/bin/env python3
"""Check the Developer ID certificate and notary API key, and optionally configure CI.

docs/macos-signing.md describes the one-time setup. Secrets go to GitHub over
stdin and are never printed, passed on a command line or saved.
"""

import argparse
import base64
import getpass
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from urllib.parse import quote

ROOT = Path(__file__).resolve().parent.parent
TEAM_ID = re.compile(r"[A-Z0-9]{10}")
KEY_ID = re.compile(r"[A-Z0-9]{10}")
ISSUER_ID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
DEVELOPER_ID_CA = "CN=Developer ID Certification Authority,OU=G2,O=Apple Inc.,C=US"
# OpenSSL 1.1 or 3, or macOS's LibreSSL. On Windows, Git for Windows has one.
OPENSSL = ["openssl"]


def find_openssl(given: str | None) -> list[str]:
    if given:
        return [given]
    if shutil.which("openssl"):
        return ["openssl"]
    for candidate in (
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Git/usr/bin/openssl.exe",
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "OpenSSL-Win64/bin/openssl.exe",
    ):
        if candidate.is_file():
            return [str(candidate)]
    raise ValueError("OpenSSL was not found; pass its path with --openssl.")


def openssl(arguments: list[str], password: str | None = None, data: bytes | None = None) -> bytes:
    environment = {**os.environ}
    if password is not None:
        environment["FLECTAR_MACOS_CERTIFICATE_PASSWORD"] = password
    result = subprocess.run([*OPENSSL, *arguments], input=data, env=environment, capture_output=True)
    if result.returncode != 0:
        raise ValueError(result.stderr.decode(errors="replace").strip() or f"openssl {arguments[0]} failed")
    return result.stdout


def read_pkcs12(path: Path, password: str, part: str) -> bytes:
    """Read the certificates ("-nokeys") or the key ("-nocerts") from a .p12."""
    arguments = ["pkcs12", "-in", str(path), part, "-passin", "env:FLECTAR_MACOS_CERTIFICATE_PASSWORD"]
    if part == "-nocerts":
        # Kept in memory only, to compare its public key with the certificate's.
        arguments.append("-nodes")
    else:
        arguments.append("-clcerts")
    try:
        return openssl(arguments, password)
    except ValueError as error:
        # OpenSSL 3 reads the older encryption that Keychain Access may use
        # only with -legacy, which LibreSSL doesn't know.
        try:
            return openssl([*arguments, "-legacy"], password)
        except ValueError:
            raise ValueError(f"Could not read {path.name}; check its password. ({error})") from None


def check_certificate(path: Path, password: str) -> dict[str, str]:
    certificates = re.findall(
        rb"-----BEGIN CERTIFICATE-----.+?-----END CERTIFICATE-----", read_pkcs12(path, password, "-nokeys"), re.S,
    )
    if len(certificates) != 1:
        raise ValueError(f"{path.name} must hold one certificate with its private key, found {len(certificates)}.")
    certificate = certificates[0]

    def field(name: str) -> str:
        output = openssl(["x509", "-noout", f"-{name}", "-nameopt", "RFC2253"], data=certificate).decode()
        return output.split("=", 1)[1].strip()

    subject = field("subject")
    issuer = field("issuer")
    common_name = re.search(r"(?:^|,)CN=((?:\\.|[^,])+)", subject)
    team = re.search(r"(?:^|,)OU=([A-Z0-9]+)(?:,|$)", subject)
    if not common_name or not common_name.group(1).startswith("Developer ID Application: "):
        raise ValueError(f"Not a Developer ID Application certificate: {subject}")
    if issuer != DEVELOPER_ID_CA:
        raise ValueError(f"Expected a certificate from Apple's {DEVELOPER_ID_CA}, not {issuer}")
    if not team or not TEAM_ID.fullmatch(team.group(1)):
        raise ValueError(f"The certificate has no Team ID: {subject}")
    try:
        openssl(["x509", "-noout", "-checkend", str(30 * 24 * 3600)], data=certificate)
    except ValueError:
        expiry = field("enddate")
        raise ValueError(f"The certificate expires within 30 days ({expiry}); create a new one.") from None

    key = read_pkcs12(path, password, "-nocerts")
    if key.count(b"PRIVATE KEY-----") != 2:
        raise ValueError(f"{path.name} must hold exactly one private key.")
    if openssl(["pkey", "-pubout"], data=key) != openssl(["x509", "-noout", "-pubkey"], data=certificate):
        raise ValueError(f"The private key in {path.name} does not belong to its certificate.")
    return {
        "name": common_name.group(1).replace("\\", ""),
        "team": team.group(1),
        "expires": field("enddate"),
    }


def check_notary_key(path: Path, key_id: str, issuer_id: str) -> None:
    if not KEY_ID.fullmatch(key_id):
        raise ValueError(f"The API key ID should be 10 letters and digits, not {key_id!r}.")
    if not ISSUER_ID.fullmatch(issuer_id):
        raise ValueError(f"The issuer ID should be a lowercase UUID, not {issuer_id!r}.")
    text = path.read_bytes()
    if not text.lstrip().startswith(b"-----BEGIN PRIVATE KEY-----"):
        raise ValueError(f"{path.name} is not an App Store Connect API key (.p8).")
    public = openssl(["pkey", "-pubout"], data=text)
    description = openssl(["pkey", "-pubin", "-noout", "-text"], data=public).decode()
    if "prime256v1" not in description and "P-256" not in description:
        raise ValueError(f"{path.name} is not the P-256 key App Store Connect issues.")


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


def github_json(arguments: list[str], body: dict | None = None):
    command = ["gh", "api", *arguments]
    if body is not None:
        command += ["--input", "-"]
    result = subprocess.run(
        command, input=json.dumps(body) if body is not None else None,
        text=True, check=True, capture_output=True,
    )
    if "--paginate" not in arguments:
        return json.loads(result.stdout) if result.stdout.strip() else None
    # Older gh releases support --paginate but not --slurp. Each page is a
    # separate JSON value and may span multiple lines, so decode the stream.
    pages = []
    decoder = json.JSONDecoder()
    remaining = result.stdout.lstrip()
    while remaining:
        page, end = decoder.raw_decode(remaining)
        pages.append(page)
        remaining = remaining[end:].lstrip()
    return pages


def protect_environment(repository: str, name: str) -> None:
    """Create the environment, or restrict one that GitHub created unrestricted.

    A workflow job that names a missing environment makes GitHub create it with
    no rules, so the release workflow may already have created this one.
    """
    endpoint = f"repos/{repository}/environments/{quote(name, safe='')}"
    pages = github_json([f"repos/{repository}/environments", "--paginate"])
    existing = next((item for page in pages for item in page["environments"] if item["name"] == name), None)
    if existing and existing.get("deployment_branch_policy"):
        policies = github_json([f"{endpoint}/deployment-branch-policies"])["branch_policies"]
        print(f"Kept the {name} environment's rules: "
              + ", ".join(f"{policy['type']} {policy['name']}" for policy in policies))
        return
    reviewers = []
    for rule in (existing or {}).get("protection_rules", []):
        for reviewer in rule.get("reviewers", []):
            reviewers.append({"type": reviewer["type"], "id": reviewer["reviewer"]["id"]})
    if not reviewers:
        # Like android-release: a person approves each run that signs.
        reviewers = [{"type": "User", "id": github_json(["user"])["id"]}]
    github_json(["--method", "PUT", endpoint], {
        "reviewers": reviewers,
        "deployment_branch_policy": {"protected_branches": False, "custom_branch_policies": True},
    })
    branch = github_json([f"repos/{repository}"])["default_branch"]
    for pattern, kind in ((branch, "branch"), ("v*", "tag")):
        github_json(["--method", "POST", f"{endpoint}/deployment-branch-policies"], {"name": pattern, "type": kind})
    print(f"Restricted the {name} environment to the {branch} branch and v* tags, with approval for each run.")


def upload(repository: str, name: str, certificate: Path, password: str, team: str,
           notary_key: Path, key_id: str, issuer_id: str) -> None:
    protect_environment(repository, name)
    secrets = {
        "FLECTAR_MACOS_CERTIFICATE_BASE64": base64.b64encode(certificate.read_bytes()).decode("ascii"),
        "FLECTAR_MACOS_CERTIFICATE_PASSWORD": password,
        "FLECTAR_MACOS_NOTARY_KEY_ID": key_id,
        "FLECTAR_MACOS_NOTARY_ISSUER_ID": issuer_id,
        "FLECTAR_MACOS_NOTARY_KEY_BASE64": base64.b64encode(notary_key.read_bytes()).decode("ascii"),
    }
    for key, value in secrets.items():
        # gh encrypts locally. Values go over stdin, never argv or terminal output.
        subprocess.run(["gh", "secret", "set", key, "--repo", repository, "--env", name],
                       input=value, text=True, check=True, stdout=subprocess.DEVNULL)
    # Not secret. The workflow checks that the certificate belongs to this
    # team, and it tells the workflow that a release must be notarized.
    subprocess.run(["gh", "variable", "set", "FLECTAR_MACOS_TEAM_ID", "--repo", repository, "--env", name,
                    "--body", team], check=True, stdout=subprocess.DEVNULL)
    print(f"Configured the five signing secrets and FLECTAR_MACOS_TEAM_ID in {repository} / {name}.")


def private_file(value: str) -> Path:
    path = Path(value).expanduser().resolve(strict=True)
    if path.is_relative_to(ROOT):
        raise ValueError(f"Keep {path.name} outside the repository.")
    return path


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
    OPENSSL[:] = find_openssl(args.openssl)

    certificate = private_file(args.certificate)
    notary_key = private_file(args.notary_key)
    key_id = args.key_id
    if key_id is None:
        match = re.fullmatch(r"AuthKey_([A-Z0-9]{10})\.p8", notary_key.name)
        if not match:
            raise ValueError("Pass --key-id; the key file is not named AuthKey_<key ID>.p8.")
        key_id = match.group(1)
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
