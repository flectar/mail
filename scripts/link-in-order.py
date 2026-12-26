#!/usr/bin/env python3
"""Link the app with the functions it uses next to each other.

Linux reads a program from the disk and maps it into memory in pieces of
64 KiB and more. A launch and everyday mail run about a fifth of the app's
code, but linkers leave functions in the order of their crates, so nearly every
piece holds some of it. Next to each other, the same functions fill a quarter
of the pieces, and most of the program stays on the disk. A launch finds them
in the order it needs them, so that the disk reads on instead of jumping about.
The app asks for those of a launch as soon as it runs (`src/launch_code.rs`).
What only the other views use, such as the calendar, follows after mail.

The Linux packages link the app with this script:

    cargo rustc --release --bin flectar-mail -- -C linker=scripts/link-in-order.py

`packaging/linux/used-functions.txt` lists the functions. The names of Rust
functions also hold hashes that change with the compiler and the crates'
versions. The app is therefore linked twice, first to see the names of this
build and then with LLD's `--symbol-ordering-file`. Without an LLD it is linked
once, in the usual order.

A used function that the list lacks costs a piece of its own, so an older list
still helps, though less with each release. Once fewer than 85% of the listed
functions are found, CI's AppImage and RPM builds ask for a new list in their
summary, and below half of them they fail. To make one, build with symbols, use
the app under Valgrind and pass on what that recorded: a launch, then mail, then
a look at every other view. A launch is written down bit by bit, which tells
when it first needs a function:

    CARGO_PROFILE_RELEASE_STRIP=none cargo build --release
    callgrind="valgrind --tool=callgrind --demangle=no"
    $callgrind --callgrind-out-file=launch --dump-every-bb=100000 target/release/flectar-mail
    $callgrind --callgrind-out-file=mail target/release/flectar-mail
    $callgrind --callgrind-out-file=views target/release/flectar-mail
    scripts/link-in-order.py --list $(ls -v launch.*) -- mail views > packaging/linux/used-functions.txt

X11 and Wayland have code of their own, so pass on a launch and mail on each.

A new list also changes what a start needs in memory, so update the usual
`program_pages` in `packaging/linux/expected-memory.toml` with the figures from
its first CI run.
"""

import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

USED_FUNCTIONS = Path(__file__).resolve().parent.parent / "packaging/linux/used-functions.txt"
# Functions of the app that the list has around those of a launch.
START, END = "flectar_launch_code_start", "flectar_launch_code_end"
SHT_SYMTAB = 2
STT_FUNC = 2


def stable_name(name):
    """The name without what differs from build to build: the hashes of crates,
    the numbers of a module's impl blocks, the offsets that refer back to other
    parts of the name, and what LLVM and GCC append to a function's copies."""
    name = re.sub(r"\.(llvm|cold|constprop|part|isra)\b.*", "", name)
    if name.startswith("_R"):
        name = re.sub(r"(?<=C)s[0-9A-Za-z]*_(?=\d)", "", name)
        name = re.sub(r"B[0-9A-Za-z]*_", "B", name)
        name = re.sub(r"(?<=[MX])s[0-9A-Za-z]*_(?=[A-Z])", "", name)
    return name


def unnumbered(name):
    """The name without the numbers in Slint's generated code. They count the
    elements of a component, so one more element renumbers those after it."""
    return re.sub(r"\d+", "", name) if "slint_generated" in name else name


def functions(executable):
    """The names in the symbol table of an executable that are functions."""
    data = Path(executable).read_bytes()
    if data[:6] != b"\x7fELF\x02\x01":
        raise ValueError(f"{executable}: expected a little-endian 64-bit ELF file")
    table = struct.unpack_from("<Q", data, 40)[0]
    entry_size, count = struct.unpack_from("<HH", data, 58)
    # Type, offset, size and linked section.
    sections = [struct.unpack_from("<4xI16xQQI", data, table + entry_size * i) for i in range(count)]
    for kind, offset, size, link in sections:
        if kind != SHT_SYMTAB:
            continue
        names = sections[link][1]
        for name, info, _, section, _, length in struct.iter_unpack("<IBBHQQ", data[offset : offset + size]):
            if info & 15 == STT_FUNC and section and length:
                yield data[names + name : data.index(0, names + name)].decode()


def in_order(names, used):
    """Those of `names` that `used` lists, in its order, and how many of those
    listed there are."""
    known = {}
    for name in names:
        known.setdefault(stable_name(name), []).append(name)
    front = dict.fromkeys(name for name in used if name in known)
    found = len(front)
    # Where elements were renumbered, all of the same kind could be the used one.
    gone = {unnumbered(name) for name in used if name not in known}
    front.update(dict.fromkeys(name for name in known if unnumbered(name) in gone))
    return [name for key in front for name in known[key]], found


def lld(arguments):
    """What makes the C compiler link with LLD, or None if there is none."""
    # Rust asks for it on x86-64, and has it on the linker's path everywhere.
    if "-fuse-ld=lld" in arguments:
        return []
    program = shutil.which("rust-lld")
    return program and [f"-B{Path(program).with_name('gcc-ld')}", "-fuse-ld=lld"]


def link(arguments):
    command = ["cc", *arguments]
    with_lld = lld(arguments)
    if with_lld is None:
        print("link-in-order: without an LLD, the functions keep their usual order", file=sys.stderr)
        return subprocess.run(command).returncode
    command += with_lld
    output = command.index("-o") + 1
    with tempfile.TemporaryDirectory(dir=Path(command[output]).parent) as directory:
        named, listing = Path(directory, "named"), Path(directory, "order")
        first = [part for part in command if part != "-Wl,--strip-all"] + ["-Wl,--strip-debug"]
        first[first.index("-o") + 1] = str(named)
        status = subprocess.run(first).returncode
        if status:
            return status
        used = USED_FUNCTIONS.read_text().split()
        front, found = in_order(functions(named), used)
        Path("target/plain").mkdir(parents=True, exist_ok=True)
        shutil.move(named, "target/plain/flectar-mail")
        listing.write_text("\n".join(front))
        count = f"this build has {found} of the {len(used)} listed functions"
        print(f"link-in-order: {count}", file=sys.stderr)
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary and found < len(used) * 0.85:
            with open(summary, "a", encoding="utf-8") as text:
                text.write(f"`scripts/link-in-order.py` needs a new list of the functions in use, as {count}.\n")
        if found < len(used) / 2 and os.environ.get("GITHUB_ACTIONS"):
            print(f"link-in-order: {USED_FUNCTIONS} is out of date, make a new list", file=sys.stderr)
            return 1
        # It would warn of every function that is in the program twice.
        ordered = ["-Xlinker", f"--symbol-ordering-file={listing}", "-Wl,--no-warn-symbol-ordering"]
        return subprocess.run([*command, *ordered]).returncode


def recorded(paths):
    """The app's functions that ran, by Callgrind's output files, in the order
    of the files. Those of the same file are sorted by their names."""
    used = {}
    for path in paths:
        objects, names, ran, in_app = {}, {}, set(), False
        with open(path, errors="replace") as lines:
            for line in lines:
                # The first mention of a name gives it a number: fn=(12) name
                entry = re.match(r"(c?)(ob|fn)=\((\d+)\)(?: (.*))?", line)
                if not entry:
                    continue
                called, kind, number, name = entry.groups()
                known = objects if kind == "ob" else names
                if name:
                    known[number] = name
                if called:
                    continue
                if kind == "ob":
                    in_app = objects[number].endswith("/flectar-mail")
                elif in_app:
                    ran.add(names[number])
        # A recursive call is counted apart, as name'2. Code without a name is
        # an address.
        ran = {re.sub(r"'\d+$", "", name) for name in ran}
        used.update(dict.fromkeys(sorted(stable_name(name) for name in ran if re.fullmatch(r"[A-Za-z_][\w.$]*", name))))
    return list(used)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--list"]:
        given = [*sys.argv[2:], "--"]
        split = given.index("--")
        launch, later = recorded(given[:split]), recorded(given[split + 1 : -1])
        for names in launch, later:
            if not any(name.startswith("_R") for name in names):
                sys.exit("link-in-order: --list LAUNCH... -- LATER..., all recorded with --demangle=no")
        print("\n".join(dict.fromkeys([START, *launch, END, *later])))
    else:
        sys.exit(link(sys.argv[1:]))
