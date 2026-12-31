#!/usr/bin/env python3
"""Link the app with the functions it uses next to each other.

Linux reads a program from the disk and maps it into memory in pieces of
64 KiB and more. A launch and everyday mail run about a fifth of the app's
code, but linkers leave functions in the order of their crates, so nearly every
piece holds some of it. Next to each other, the same functions fill a quarter
of the pieces, and most of the program stays on the disk. A launch finds them
in the order it needs them, so that the disk reads on instead of jumping about.
The app asks for those of a launch as soon as it runs (`src/launch_code.rs`).
What nothing but a launch uses comes first, and leaves the app's memory at its
first rest. What only the other views use, such as the calendar, follows after
mail.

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
when it first needs a function. That build doesn't use this script, which
leaves equal functions only one of their names:

    CARGO_PROFILE_RELEASE_STRIP=none cargo build --release
    callgrind="valgrind --tool=callgrind --demangle=no"
    $callgrind --callgrind-out-file=launch --dump-every-bb=100000 target/release/flectar-mail
    $callgrind --callgrind-out-file=mail target/release/flectar-mail
    $callgrind --callgrind-out-file=views target/release/flectar-mail
    scripts/link-in-order.py --list $(ls -v launch.*) -- mail views > packaging/linux/used-functions.txt

X11 and Wayland have code of their own, so pass on a launch and mail on each.
What runs by itself counts as well: with mail, let the app rest for a while and
let mail arrive. A function that only the launches show leaves the memory.

A new list also changes what a start needs in memory, so update the usual
`program_pages` in `packaging/linux/expected-memory.toml` with the figures from
its first CI run.

LLD also keeps code and constants that are equal only once. Each crate has its
own copy of the tables it takes from another one, of the file names and lines
for errors in generic code, and of generic functions that come out the same for
two types. A table with addresses in it is changed at every start, so each copy
of it takes memory. What has an address of its own by Rust's rules, such as a
`static`, stays as it is (`list_named`).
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
# Functions of the app that the list has around those of a launch, and after
# those that nothing else uses.
START, END = "flectar_launch_code_start", "flectar_launch_code_end"
ONLY_END = "flectar_launch_only_end"
SHT_SYMTAB = 2
SHT_LLVM_ADDRSIG = 0x6FFF4C03
SHF_EXCLUDE = 0x80000000
SHN_LORESERVE = 0xFF00
STT_OBJECT, STT_FUNC = 1, 2
STT_SECTION, STT_FILE = 3, 4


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


def places(executable):
    """The functions in the symbol table of an executable, as names and
    addresses."""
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
        for name, info, _, section, address, length in struct.iter_unpack("<IBBHQQ", data[offset : offset + size]):
            if info & 15 == STT_FUNC and section and length:
                yield data[names + name : data.index(0, names + name)].decode(), address


def functions(executable):
    """The names in the symbol table of an executable that are functions."""
    return (name for name, _ in places(executable))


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


def without_shared(front, addresses):
    """`front`, with those before ONLY_END whose code is also one's after it
    moved behind it. LLD keeps equal functions once, at the first of their
    places in the order, where the app would let go of what it still uses."""
    if ONLY_END not in front:
        return front
    at = front.index(ONLY_END)
    later = {address for name in front[at:] for address in addresses[name]}
    only, shared = [], []
    for name in front[:at]:
        (only if later.isdisjoint(addresses[name]) else shared).append(name)
    return [*only, ONLY_END, *shared, *front[at + 1 :]]


def uleb128(number):
    """The number in the variable length that ELF tables of indexes use."""
    encoded = bytearray()
    while number > 127:
        encoded.append(number & 127 | 128)
        number >>= 7
    return bytes([*encoded, number])


def list_named(path):
    """Add the list of the symbols whose addresses matter to an object file of
    Rust's, as Clang does with its own. `--icf=safe` merges what is not in it.

    Without that list LLD merges nothing. Rust makes no promise about the address
    of a function, or of a constant without a name (`unnamed_addr`). Such a
    constant has no symbol, or one that starts with `anon.` if several object
    files share it. The names of Rust's functions start with `_R`. What another
    file defines is listed too, as Rust may compare the address of a C function,
    and has no kind here."""
    with open(path, "r+b") as file:
        header = file.read(64)
        if header[:6] != b"\x7fELF\x02\x01":
            raise ValueError(f"{path}: expected a little-endian 64-bit ELF file")
        table = struct.unpack_from("<Q", header, 40)[0]
        size, count = struct.unpack_from("<HH", header, 58)
        file.seek(table)
        # With 65,280 sections or more, the first entry has their number.
        first = file.read(size)
        count = count or struct.unpack_from("<Q", first, 32)[0]
        entries = bytearray(first + file.read(size * (count - 1)))
        kinds = [struct.unpack_from("<I", entries, size * i + 4)[0] for i in range(count)]
        if SHT_SYMTAB not in kinds or SHT_LLVM_ADDRSIG in kinds:
            return

        def content(section):
            offset, length, link = struct.unpack_from("<QQI", entries, size * section + 24)
            file.seek(offset)
            return file.read(length), link

        symbols = kinds.index(SHT_SYMTAB)
        data, link = content(symbols)
        names = content(link)[0]
        free = {STT_FUNC: b"_R", STT_OBJECT: b"anon."}
        listed = b"".join(
            uleb128(index)
            for index, (name, info, *_) in enumerate(struct.iter_unpack("<IBBHQQ", data))
            if index
            and info & 15 not in (STT_SECTION, STT_FILE)
            and not names.startswith(free.get(info & 15, (b"_R", b"anon.")), name)
        )
        at = file.seek(0, os.SEEK_END)
        file.write(listed + bytes(-(at + len(listed)) % 8))
        table = file.tell()
        entries += struct.pack("<IIQQQQIIQQ", 0, SHT_LLVM_ADDRSIG, SHF_EXCLUDE, 0, at, len(listed), symbols, 0, 1, 0)
        count += 1
        if count >= SHN_LORESERVE:
            struct.pack_into("<Q", entries, 32, count)
            count = 0
        file.write(entries)
        file.seek(40)
        file.write(struct.pack("<Q", table))
        file.seek(60)
        file.write(struct.pack("<H", count))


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
    for part in arguments:
        if part.endswith(".rcgu.o"):
            list_named(part)
    command += [*with_lld, "-Wl,--icf=safe"]
    output = command.index("-o") + 1
    with tempfile.TemporaryDirectory(dir=Path(command[output]).parent) as directory:
        named, listing = Path(directory, "named"), Path(directory, "order")
        first = [part for part in command if part != "-Wl,--strip-all"] + ["-Wl,--strip-debug"]
        first[first.index("-o") + 1] = str(named)
        status = subprocess.run(first).returncode
        if status:
            return status
        used = USED_FUNCTIONS.read_text().split()
        addresses = {}
        for name, address in places(named):
            addresses.setdefault(name, set()).add(address)
        front, found = in_order(addresses, used)
        Path("target/plain").mkdir(parents=True, exist_ok=True)
        shutil.move(named, "target/plain/flectar-mail")
        listing.write_text("\n".join(without_shared(front, addresses)))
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
        # An AppImage reads the code between them ahead (scripts/linux-elf.py),
        # and only names for the dynamic linker stay in a stripped program.
        marks = [part for mark in (START, END) for part in ("-Xlinker", f"--export-dynamic-symbol={mark}")]
        return subprocess.run([*command, *ordered, *marks]).returncode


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
        still = set(later)
        only = [name for name in launch if name not in still]
        both = [name for name in launch if name in still]
        print("\n".join(dict.fromkeys([START, *only, ONLY_END, *both, END, *later])))
    else:
        sys.exit(link(sys.argv[1:]))
