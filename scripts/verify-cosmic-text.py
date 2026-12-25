#!/usr/bin/env python3
"""Check the composer shaper against the published sources and local patches."""

import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
CRATE = "cosmic-text"
PATCHES = ROOT / "patches" / CRATE
META = json.loads((PATCHES / "upstream.json").read_text())
VERSION = META["version"]


def extract(archive, dest):
    if hashlib.sha256(archive).hexdigest() != META["sha256"]:
        raise RuntimeError("cosmic-text archive checksum differs from metadata")
    # Keep the library, provenance, documentation and licenses. Upstream's
    # examples, integration tests and benchmarks need their own font collection.
    keep = {".cargo_vcs_info.json", "Cargo.toml", "Cargo.toml.orig",
            "README.md", "LICENSE-APACHE", "LICENSE-MIT"}
    with tarfile.open(fileobj=io.BytesIO(archive)) as source:
        for member in source:
            path = Path(member.name).relative_to(f"{CRATE}-{VERSION}")
            if not member.isfile() or ".." in path.parts:
                raise RuntimeError(f"Unsafe archive member: {member.name}")
            if path.parts[0] != "src" and str(path) not in keep:
                continue
            target = dest / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(source.extractfile(member).read())
    provenance = json.loads((dest / ".cargo_vcs_info.json").read_text())
    if provenance["git"]["sha1"] != META["revision"]:
        raise RuntimeError("cosmic-text release revision differs from metadata")


def files(root):
    return {p.relative_to(root): p.read_bytes() for p in root.rglob("*")
            if p.is_file() and p.relative_to(root) != Path("Cargo.lock")}


def main():
    url = f"https://static.crates.io/crates/{CRATE}/{CRATE}-{VERSION}.crate"
    with urllib.request.urlopen(url, timeout=60) as response:
        archive = response.read()
    with tempfile.TemporaryDirectory(prefix="mail-cosmic-") as tmp:
        tree = Path(tmp)
        extract(archive, tree / "crates" / CRATE)
        for patch in sorted(PATCHES.glob("*.patch")):
            subprocess.run(["git", "apply", str(patch)], check=True, cwd=tree)
        expected = files(tree / "crates" / CRATE)
        actual = files(ROOT / "crates" / CRATE)
        for name in sorted(expected.keys() | actual.keys()):
            if expected.get(name) != actual.get(name):
                raise RuntimeError(f"Vendored source differs: crates/{CRATE}/{name}")

    for workspace in [ROOT, ROOT / "platform/android", ROOT / "platform/ohos"]:
        manifest = tomllib.loads((workspace / "Cargo.toml").read_text())
        patch = manifest["patch"]["crates-io"].get(CRATE, {}).get("path")
        if not patch or (workspace / patch).resolve() != ROOT / "crates" / CRATE:
            raise RuntimeError(f"Missing cosmic-text patch in {workspace}")
        lock = tomllib.loads((workspace / "Cargo.lock").read_text())
        entries = [p for p in lock["package"] if p["name"] == CRATE]
        if len(entries) != 1 or entries[0]["version"] != VERSION or "source" in entries[0]:
            raise RuntimeError(f"{workspace} must resolve to the local cosmic-text")
    print("cosmic-text source, patches, manifests and lockfiles verified.")


if __name__ == "__main__":
    main()
