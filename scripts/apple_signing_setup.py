"""Checks and GitHub uploads shared by the Apple signing setup scripts.

configure-macos-signing.py (Developer ID, docs/macos-signing.md) and
configure-app-store-signing.py (App Store, docs/ios-app-store.md) check the
owner's certificate and App Store Connect API key with these, then protect a
GitHub environment and upload the secrets to it. Secrets go to GitHub over
stdin and are never printed, passed on a command line or saved.
"""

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
# RFC 2253 prints a name from its last part to its first, so the country that
# ends Apple's names comes first here.
DEVELOPER_ID_CA = "C=US,O=Apple Inc.,OU=G2,CN=Developer ID Certification Authority"
# The intermediates that issue Apple Distribution certificates
# (https://www.apple.com/certificateauthority/), as OpenSSL prints them.
WWDR_CA = re.compile(r"C=US,O=Apple Inc\.,OU=G[3-9],CN=Apple Worldwide Developer Relations Certification Authority")
# Each kind of certificate: the start of its common name and its issuer.
KINDS = {
    "developer-id": ("Developer ID Application: ", re.compile(re.escape(DEVELOPER_ID_CA))),
    "distribution": ("Apple Distribution: ", WWDR_CA),
}
# OpenSSL 1.1 or 3, or macOS's LibreSSL. On Windows, Git for Windows has one.
OPENSSL = ["openssl"]
PASSWORD_VARIABLE = "FLECTAR_SIGNING_SETUP_PASSWORD"
BYPASS_SETTING = "Allow administrators to bypass configured protection rules"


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
        environment[PASSWORD_VARIABLE] = password
    result = subprocess.run([*OPENSSL, *arguments], input=data, env=environment, capture_output=True)
    if result.returncode != 0:
        raise ValueError(result.stderr.decode(errors="replace").strip() or f"openssl {arguments[0]} failed")
    return result.stdout


def read_pkcs12(path: Path, password: str, part: str) -> bytes:
    """Read the certificates ("-nokeys") or the key ("-nocerts") from a .p12."""
    arguments = ["pkcs12", "-in", str(path), part, "-passin", f"env:{PASSWORD_VARIABLE}"]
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


def check_certificate(path: Path, password: str, kind: str = "developer-id") -> dict[str, str]:
    """Check that a .p12 holds one certificate of `kind` with its key.

    Returns its common name, Team ID, expiry date, and the certificate as DER,
    which a provisioning profile lists.
    """
    prefix, issuers = KINDS[kind]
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
    if not common_name or not common_name.group(1).startswith(prefix):
        raise ValueError(f"Not a {prefix.rstrip(': ')} certificate: {subject}")
    if not issuers.fullmatch(issuer):
        raise ValueError(f"Expected a certificate from Apple's {issuers.pattern.replace(chr(92), '')}, not {issuer}")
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
        "der": openssl(["x509", "-outform", "DER"], data=certificate),
    }


def check_api_key(path: Path, key_id: str, issuer_id: str) -> None:
    """Check an App Store Connect API key file and its IDs."""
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


def key_id_from_name(path: Path, given: str | None) -> str:
    if given is not None:
        return given
    match = re.fullmatch(r"AuthKey_([A-Z0-9]{10})\.p8", path.name)
    if not match:
        raise ValueError("Pass --key-id; the key file is not named AuthKey_<key ID>.p8.")
    return match.group(1)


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


def environment_rules(repository: str, name: str) -> tuple[dict, set[tuple[str, str]]]:
    endpoint = f"repos/{repository}/environments/{quote(name, safe='')}"
    environment = github_json([endpoint])
    policies = {
        (item["name"], item.get("type", "branch"))
        for page in github_json([f"{endpoint}/deployment-branch-policies", "--paginate"])
        for item in page["branch_policies"]
    }
    return environment, policies


def protect_environment(repository: str, name: str) -> None:
    """Bring the environment to the rules of the other release environments.

    A workflow job that names a missing environment makes GitHub create it with
    no rules, so the release workflow may already have created this one. The
    secrets go up only once it admits the default branch and v* tags alone,
    needs a reviewer's approval, and lets no administrator bypass that.
    """
    endpoint = f"repos/{repository}/environments/{quote(name, safe='')}"
    pages = github_json([f"repos/{repository}/environments", "--paginate"])
    existing = next((item for page in pages for item in page["environments"] if item["name"] == name), None) or {}
    branch = github_json([f"repos/{repository}"])["default_branch"]
    wanted = {(branch, "branch"), ("v*", "tag")}
    policy = existing.get("deployment_branch_policy") or {}
    # Branch rules exist only in this mode; GitHub lists none otherwise.
    if policy.get("custom_branch_policies"):
        current = github_json([f"{endpoint}/deployment-branch-policies", "--paginate"])
        extra = {
            (item["name"], item.get("type", "branch")) for page in current for item in page["branch_policies"]
        } - wanted
        if extra:
            raise ValueError(f"The {name} environment also admits "
                             + ", ".join(f"{kind} {pattern}" for pattern, kind in sorted(extra))
                             + ". Remove those rules and run this again.")
    reviewers = [
        {"type": reviewer["type"], "id": reviewer["reviewer"]["id"]}
        for rule in existing.get("protection_rules", []) for reviewer in rule.get("reviewers", [])
    ]
    if not reviewers or not policy.get("custom_branch_policies") or policy.get("protected_branches"):
        # Like android-release: a person approves each run that signs.
        reviewers = reviewers or [{"type": "User", "id": github_json(["user"])["id"]}]
        github_json(["--method", "PUT", endpoint], {
            "reviewers": reviewers,
            "deployment_branch_policy": {"protected_branches": False, "custom_branch_policies": True},
        })
    _, current = environment_rules(repository, name)
    for pattern, kind in sorted(wanted - current):
        github_json(["--method", "POST", f"{endpoint}/deployment-branch-policies"], {"name": pattern, "type": kind})

    # Read it back, and upload nothing unless every rule holds.
    environment, current = environment_rules(repository, name)
    problems = []
    if not any(rule.get("type") == "required_reviewers" and rule.get("reviewers")
               for rule in environment.get("protection_rules", [])):
        problems.append("it has no required reviewer")
    if environment.get("deployment_branch_policy") != {"protected_branches": False, "custom_branch_policies": True}:
        problems.append("it isn't limited to selected branches and tags")
    if current != wanted:
        problems.append("it admits " + (", ".join(f"{kind} {pattern}" for pattern, kind in sorted(current))
                                        or "nothing") + f", not only branch {branch} and tag v*")
    if environment.get("can_admins_bypass", True):
        # GitHub's API documents no field to turn this off, so only the
        # settings page can.
        problems.append(f"administrators may bypass its rules. Clear \"{BYPASS_SETTING}\" under "
                        f"Settings, Environments, {name}")
    if problems:
        raise ValueError(f"Nothing was uploaded, because in the {name} environment "
                         + "; ".join(problems) + ". Then run this again.")
    print(f"The {name} environment admits only the {branch} branch and v* tags, with approval for each run "
          "and no administrator bypass.")


def upload(repository: str, name: str, secrets: dict[str, str], variables: dict[str, str]) -> None:
    """Protect the environment, then store its secrets and the repository variables."""
    protect_environment(repository, name)
    for key, value in secrets.items():
        # gh encrypts locally. Values go over stdin, never argv or terminal output.
        subprocess.run(["gh", "secret", "set", key, "--repo", repository, "--env", name],
                       input=value, text=True, check=True, stdout=subprocess.DEVNULL)
    for key, value in variables.items():
        # Not secret, and repository variables rather than environment ones:
        # once set, a release whose environment lost its secrets fails
        # instead of quietly skipping the signing. Forks don't get them.
        subprocess.run(["gh", "variable", "set", key, "--repo", repository, "--body", value],
                       check=True, stdout=subprocess.DEVNULL)


def private_file(value: str) -> Path:
    path = Path(value).expanduser().resolve(strict=True)
    if path.is_relative_to(ROOT):
        raise ValueError(f"Keep {path.name} outside the repository.")
    return path
