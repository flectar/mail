#!/usr/bin/env python3
"""Reconstruct the pinned skrifa crate with its patches."""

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
PATCHES = ROOT / "patches/skrifa"
CRATE = "skrifa"


def files(root):
    return {
        p.relative_to(root): p.read_bytes()
        for p in root.rglob("*")
        if p.is_file() and p.relative_to(root) != Path("Cargo.lock")
    }


def main():
    metadata = json.loads((PATCHES / "upstream.json").read_text())
    version = metadata["version"]
    url = f"https://static.crates.io/crates/{CRATE}/{CRATE}-{version}.crate"
    with urllib.request.urlopen(url, timeout=60) as response:
        archive = response.read()
    if hashlib.sha256(archive).hexdigest() != metadata["sha256"]:
        raise RuntimeError("skrifa archive checksum differs from metadata")
    with tempfile.TemporaryDirectory(prefix="mail-skrifa-") as tmp:
        tree = Path(tmp)
        with tarfile.open(fileobj=io.BytesIO(archive)) as source:
            prefix = f"{CRATE}-{version}/"
            for member in source.getmembers():
                if (not member.isfile() or not member.name.startswith(prefix)
                        or ".." in Path(member.name).parts):
                    raise RuntimeError(f"Unsafe archive member: {member.name}")
                dest = tree / "crates" / CRATE / member.name[len(prefix):]
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(source.extractfile(member).read())
        provenance = json.loads((tree / "crates" / CRATE / ".cargo_vcs_info.json").read_text())
        if provenance["git"]["sha1"] != metadata["revision"]:
            raise RuntimeError("skrifa release revision differs from metadata")
        for patch in sorted(PATCHES.glob("*.patch")):
            subprocess.run(["git", "apply", str(patch)], check=True, cwd=tree)
        expected = files(tree / "crates" / CRATE)
        actual = files(ROOT / "crates" / CRATE)
        for name in sorted(expected.keys() | actual.keys()):
            if expected.get(name) != actual.get(name):
                raise RuntimeError(f"Vendored source differs: crates/{CRATE}/{name}")

    # No other platform's manifest needs the patches, which change Windows alone.
    patches = tomllib.loads((ROOT / "Cargo.toml").read_text())["patch"]["crates-io"]
    if patches.get(CRATE) != {"path": f"crates/{CRATE}"}:
        raise RuntimeError("Missing skrifa patch in Cargo.toml")
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    local = [p["version"] for p in packages if p["name"] == CRATE and "source" not in p]
    if local != [version]:
        raise RuntimeError(f"Cargo.lock: {CRATE} {version} must resolve to the local crate")
    print("skrifa source checksum, patches, manifest, and lockfile verified.")


if __name__ == "__main__":
    main()
