#!/usr/bin/env python3
"""Rebuild the crates behind Slint's generated code from their releases and patches."""

import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
PATCHES = ROOT / "patches/slint-compiler"


def excluded(name, patterns):
    return any(name == p or (p.endswith("/") and name.startswith(p)) for p in patterns)


def files(root, metadata):
    return {
        name: p.read_bytes()
        for p in root.rglob("*")
        if p.is_file() and not excluded(name := p.relative_to(root).as_posix(), metadata["excluded"])
    }


def unpack(crate, metadata, tree):
    version = metadata["version"]
    url = f"https://static.crates.io/crates/{crate}/{crate}-{version}.crate"
    with urllib.request.urlopen(url, timeout=60) as response:
        archive = response.read()
    if hashlib.sha256(archive).hexdigest() != metadata["sha256"]:
        raise RuntimeError(f"{crate} archive checksum differs from metadata")
    prefix = f"{crate}-{version}/"
    with tarfile.open(fileobj=io.BytesIO(archive)) as source:
        for member in source.getmembers():
            if (not member.isfile() or not member.name.startswith(prefix)
                    or ".." in PurePosixPath(member.name).parts):
                raise RuntimeError(f"Unsafe archive member: {member.name}")
            name = member.name[len(prefix):]
            if excluded(name, metadata["excluded"]):
                continue
            dest = tree / "crates" / crate / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(source.extractfile(member).read())
    provenance = json.loads((tree / "crates" / crate / ".cargo_vcs_info.json").read_text())
    if provenance["git"]["sha1"] != metadata["revision"]:
        raise RuntimeError(f"{crate} release revision differs from metadata")


def main():
    crates = json.loads((PATCHES / "upstream.json").read_text())
    with tempfile.TemporaryDirectory(prefix="mail-slint-compiler-") as tmp:
        tree = Path(tmp)
        for crate, metadata in crates.items():
            unpack(crate, metadata, tree)
        for patch in sorted(PATCHES.glob("*.patch")):
            subprocess.run(["git", "apply", str(patch)], check=True, cwd=tree)
        for crate, metadata in crates.items():
            expected = files(tree / "crates" / crate, metadata)
            actual = files(ROOT / "crates" / crate, metadata)
            for name in sorted(expected.keys() | actual.keys()):
                if expected.get(name) != actual.get(name):
                    raise RuntimeError(f"Vendored source differs: crates/{crate}/{name}")

    for manifest, prefix in [
        ("Cargo.toml", ""),
        ("platform/android/Cargo.toml", "../../"),
        ("platform/ohos/Cargo.toml", "../../"),
    ]:
        patches = tomllib.loads((ROOT / manifest).read_text())["patch"]["crates-io"]
        lockfile = ROOT / Path(manifest).with_name("Cargo.lock")
        packages = tomllib.loads(lockfile.read_text())["package"]
        for crate, metadata in crates.items():
            if patches.get(crate) != {"path": f"{prefix}crates/{crate}"}:
                raise RuntimeError(f"Missing {crate} patch in {manifest}")
            resolved = [p for p in packages if p["name"] == crate]
            if (len(resolved) != 1 or resolved[0]["version"] != metadata["version"]
                    or "source" in resolved[0]):
                raise RuntimeError(f"{lockfile}: {crate} must resolve to the local crate")
    print("Slint compiler source checksums, patches, manifests, and lockfiles verified.")


if __name__ == "__main__":
    main()
