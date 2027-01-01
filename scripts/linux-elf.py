#!/usr/bin/env python3
"""Name and check the ELF files of a Linux package.

`arch EXECUTABLE` prints the package architecture names of the executable
being packaged: its machine name (AppImage and RPM), Debian architecture and
PDFium archive, for example `aarch64 arm64 linux-arm64`. Packages describe the
executable they contain rather than the build machine, because a 64-bit
kernel can run a 32-bit userland.

`verify PATH...` checks every ELF file at or below the paths. They must all be
built for one machine, and every load segment must be aligned for the largest
page size that machine's kernels use. Arm64 kernels use 4, 16 or 64 KiB pages
(the Raspberry Pi 5 kernel uses 16 KiB), and they cannot load a segment that
is aligned only for 4 KiB pages. A program must also have full RELRO: the
loader resolves its symbols at the start and makes their table read-only. Rust
is told to use partial RELRO, so that it calls the app's own functions
directly, and the linker to complete it.

`read-ahead EXECUTABLE PATH` prints the parts of the app that every start
needs, in that order, for the AppImage's runtime: a line each with the offset,
the length and PATH, the executable's place in the package. First comes what
the dynamic linker reads to load the app and what it changes, then the code of
a launch, which scripts/link-in-order.py puts between two marks.
"""

import argparse
import os
import struct
from pathlib import Path

PT_LOAD = 1
PT_DYNAMIC = 2
PT_INTERP = 3
PT_GNU_RELRO = 0x6474E552
DT_FLAGS = 30
DF_BIND_NOW = 8
SHT_NOBITS = 8
SHT_DYNSYM = 11
SHF_ALLOC = 2
CODE_MARKS = "flectar_launch_code_start", "flectar_launch_code_end"

# ELF e_machine: machine name, Debian architecture, PDFium archive and the
# largest page size its Linux kernels use.
MACHINES = {
    62: ("x86_64", "amd64", "linux-x64", 4096),
    183: ("aarch64", "arm64", "linux-arm64", 65536),
}


def read_elf(path):
    """Return the machine and load segments of an ELF file, or None for other files."""
    with open(path, "rb") as stream:
        header = stream.read(64)
        if header[:4] != b"\x7fELF":
            return None
        if len(header) < 64 or header[4:6] != b"\x02\x01":
            raise ValueError(f"{path}: expected a little-endian 64-bit ELF file")
        machine = struct.unpack_from("<H", header, 18)[0]
        table_offset = struct.unpack_from("<Q", header, 32)[0]
        entry_size, count = struct.unpack_from("<HH", header, 54)
        if entry_size < 56:
            raise ValueError(f"{path}: invalid ELF program headers")
        stream.seek(table_offset)
        table = stream.read(entry_size * count)
    if len(table) != entry_size * count:
        raise ValueError(f"{path}: truncated ELF program headers")
    loads = []
    for entry in range(0, len(table), entry_size):
        if struct.unpack_from("<I", table, entry)[0] == PT_LOAD:
            offset, address = struct.unpack_from("<QQ", table, entry + 8)
            alignment = struct.unpack_from("<Q", table, entry + 48)[0]
            loads.append((offset, address, alignment))
    return machine, loads


def has_full_relro(path):
    """Whether a program's relocated tables are read-only once it runs. True for
    files that aren't programs."""
    with open(path, "rb") as stream:
        header = stream.read(64)
        stream.seek(struct.unpack_from("<Q", header, 32)[0])
        entry_size, count = struct.unpack_from("<HH", header, 54)
        entries = [stream.read(entry_size) for _ in range(count)]
        segments = {struct.unpack_from("<I", entry)[0]: entry for entry in entries}
        if PT_INTERP not in segments:
            return True
        if PT_GNU_RELRO not in segments or PT_DYNAMIC not in segments:
            return False
        stream.seek(struct.unpack_from("<Q", segments[PT_DYNAMIC], 8)[0])
        dynamic = stream.read(struct.unpack_from("<Q", segments[PT_DYNAMIC], 32)[0])
    tags = dict(struct.iter_unpack("<QQ", dynamic))
    return bool(tags.get(DT_FLAGS, 0) & DF_BIND_NOW)


def machine_names(machine, path):
    if machine not in MACHINES:
        raise ValueError(f"{path}: unsupported ELF machine {machine}")
    return MACHINES[machine]


def architecture(path):
    elf = read_elf(path)
    if elf is None:
        raise ValueError(f"{path} is not an ELF file")
    return machine_names(elf[0], path)[:3]


def elf_files(paths):
    for path in map(Path, paths):
        if not path.is_dir():
            # Name the problem when an expected executable is missing or broken.
            elf = read_elf(path)
            if elf is None:
                raise ValueError(f"{path} is not an ELF file")
            yield path, elf
            continue
        for directory, _, names in sorted(os.walk(path)):
            for name in sorted(names):
                candidate = Path(directory, name)
                # Symlinks name files that the walk already visits.
                if candidate.is_symlink() or not candidate.is_file():
                    continue
                if (elf := read_elf(candidate)) is not None:
                    yield candidate, elf


def verify(paths):
    """Check every ELF file below the paths; return the machine names and file count."""
    first = None
    count = 0
    for path, (machine, loads) in elf_files(paths):
        name, _, _, page_size = machine_names(machine, path)
        if first is None:
            first = (machine, path)
        elif machine != first[0]:
            raise ValueError(f"{path} is built for {name}, but {first[1]} for {MACHINES[first[0]][0]}")
        if not loads:
            raise ValueError(f"{path}: missing ELF load segments")
        for offset, address, alignment in loads:
            if alignment < page_size or offset % page_size != address % page_size:
                raise ValueError(
                    f"{path}: a load segment cannot be mapped with the "
                    f"{page_size // 1024} KiB pages that {name} kernels can use"
                )
        if not has_full_relro(path):
            raise ValueError(f"{path}: the program lacks full RELRO")
        count += 1
    if first is None:
        raise ValueError("no ELF files found in " + ", ".join(map(str, paths)))
    return MACHINES[first[0]], count


def read_ahead(path):
    """Return the offsets and lengths of what every start of the app needs."""
    if read_elf(path) is None:
        raise ValueError(f"{path} is not an ELF file")
    data = Path(path).read_bytes()
    table = struct.unpack_from("<Q", data, 40)[0]
    entry_size, count, names_index = struct.unpack_from("<HHH", data, 58)
    # Name, type, flags, address, offset, size and linked section.
    sections = [struct.unpack_from("<IIQQQQI", data, table + entry_size * i) for i in range(count)]

    def text(section, offset):
        start = sections[section][4] + offset
        return data[start : data.index(0, start)].decode()

    named = {text(names_index, section[0]): section for section in sections}
    for name in (".rela.dyn", ".data.rel.ro"):
        if name not in named:
            raise ValueError(f"{path}: has no section {name}")
    _, _, _, _, offset, size, _ = named[".rela.dyn"]
    parts = [(0, offset + size)]
    # The linker puts the changed data last. What patchelf moves comes after
    # it, and in a build with symbols those lie between the two.
    changed = named[".data.rel.ro"][4]
    loaded = sorted(
        (at, at + length)
        for _, kind, flags, _, at, length, _ in sections
        if flags & SHF_ALLOC and kind != SHT_NOBITS and length and at >= changed
    )
    start, end = loaded[0]
    for at, until in loaded[1:]:
        if at - end > 64 * 1024:
            parts.append((start, end - start))
            start = at
        end = until
    parts.append((start, end - start))

    marks = {}
    for _, kind, _, _, offset, size, names in sections:
        if kind != SHT_DYNSYM:
            continue
        for name, _, _, section, address, _ in struct.iter_unpack("<IBBHQQ", data[offset : offset + size]):
            if section and text(names, name) in CODE_MARKS:
                marks[text(names, name)] = sections[section][4] + address - sections[section][3]
    # Without an LLD, the functions keep their usual order (scripts/link-in-order.py).
    if len(marks) == 2:
        start, end = (marks[name] for name in CODE_MARKS)
        if 1024 * 1024 <= end - start < 64 * 1024 * 1024:
            parts.append((start, end - start))
    return parts


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    commands = parser.add_subparsers(dest="command", required=True)
    names = commands.add_parser("arch", help="print the package architecture names")
    names.add_argument("executable", type=Path)
    check = commands.add_parser("verify", help="check machines, page alignment and RELRO")
    check.add_argument("paths", nargs="+", type=Path)
    ahead = commands.add_parser("read-ahead", help="print what every start of the app reads")
    ahead.add_argument("executable", type=Path)
    ahead.add_argument("path", help="where the package has it")
    args = parser.parse_args()
    try:
        if args.command == "arch":
            print(" ".join(architecture(args.executable)))
        elif args.command == "read-ahead":
            for offset, length in read_ahead(args.executable):
                print(offset, length, args.path)
        else:
            (machine, _, _, page_size), count = verify(args.paths)
            files = "file" if count == 1 else "files"
            print(f"Checked {count} {machine} ELF {files}: load segments fit {page_size // 1024} KiB pages")
    except (OSError, ValueError) as error:
        raise SystemExit(str(error)) from error


if __name__ == "__main__":
    main()
