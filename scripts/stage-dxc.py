#!/usr/bin/env python3
"""Stage Microsoft's checksum-pinned DirectX Shader Compiler for Windows packaging.

The GPU renderer draws through DX12 on Windows. wgpu compiles its shaders with
dxcompiler.dll when it sits beside the executable and falls back to the much
slower d3dcompiler_47.dll otherwise, which holds the window back for seconds.
"""
import argparse
import hashlib
import io
import json
import pathlib
import urllib.request
import zipfile

VERSION = "1.10.2611.19"
URL = f"https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.dxc/{VERSION}/microsoft.direct3d.dxc.{VERSION}.nupkg"
CHECKSUM = "df55c8830e00dbda9b43331bc9fded0c48f9429f5ca1a5349d8b5aac4bb22a9d"
LIBRARIES = {
    "x64": "build/native/bin/x64/dxcompiler.dll",
    "arm64": "build/native/bin/arm64/dxcompiler.dll",
}
# The package's release notes apply this licence to every file but d3d12shader.h.
LICENSE = "LICENSE-LLVM.txt"


def stage(arch, destination, package=None):
    if package:
        data = package.read_bytes()
    else:
        with urllib.request.urlopen(URL, timeout=60) as response:
            data = response.read(128 * 1024 * 1024 + 1)
    if hashlib.sha256(data).hexdigest() != CHECKSUM:
        raise ValueError("DirectX Shader Compiler package checksum mismatch")
    licenses = destination / "LICENSES" / "DirectX Shader Compiler"
    licenses.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        (destination / "dxcompiler.dll").write_bytes(archive.read(LIBRARIES[arch]))
        (licenses / LICENSE).write_bytes(archive.read(LICENSE))
    (licenses / "build.json").write_text(
        json.dumps({"version": VERSION, "sha256": CHECKSUM, "url": URL}, indent=2) + "\n"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=LIBRARIES)
    parser.add_argument("destination", type=pathlib.Path)
    parser.add_argument("--package", type=pathlib.Path, help="an already downloaded copy of the package")
    args = parser.parse_args()
    stage(args.arch, args.destination, args.package)
