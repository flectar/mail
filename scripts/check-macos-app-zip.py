#!/usr/bin/env python3
"""Refuse an app ZIP that could write outside the folder it is unpacked in.

Usage: python3 -I scripts/check-macos-app-zip.py ADHOC_ZIP

sign-macos-release.sh unpacks the ZIP from the build job next to its keys
and scripts. The app holds only files and folders, so any other entry, such
as a link, and any absolute path or ".." is refused. The ZIP must also read
cleanly: every entry's local header matches the central directory, the
entries follow each other with nothing hidden between them, and every CRC is
right. A tool that reads the local headers in order then sees the same
entries as one that reads the directory.
"""

import stat
import struct
import sys
import zipfile

LOCAL_HEADER = struct.Struct("<4s2B4HL2L2H")
LOCAL_SIGNATURE = b"PK\x03\x04"
DESCRIPTOR_SIGNATURE = b"PK\x07\x08"
USES_DESCRIPTOR = 1 << 3
ALLOWED_TYPES = (0, stat.S_IFREG, stat.S_IFDIR)


class Refused(Exception):
    pass


def check_entry(info):
    name = info.orig_filename
    if not name or "\0" in name:
        raise Refused(f"The app ZIP has an entry with an unusable name: {name!r}")
    # The type is in the Unix mode, whatever system the entry says made it.
    # An entry without one is a plain file.
    kind = stat.S_IFMT(info.external_attr >> 16)
    if kind not in ALLOWED_TYPES:
        raise Refused(f"The app ZIP holds {name!r}, which is not a file or a folder.")
    if name[0] in "/\\" or (len(name) > 1 and name[1] == ":"):
        raise Refused(f"The app ZIP holds {name!r}, an absolute path.")
    if ".." in name.replace("\\", "/").split("/"):
        raise Refused(f"The app ZIP holds {name!r}, a path out of its folder.")


def descriptor_sizes(file, info, offset):
    """The lengths a data descriptor at offset could have, given the entry."""
    file.seek(offset)
    data = file.read(28)
    sizes = set()
    for start in (0, 4):
        if start and data[:4] != DESCRIPTOR_SIGNATURE:
            continue
        for size_format in ("<LL", "<QQ"):
            end = start + 4 + struct.calcsize(size_format)
            if len(data) >= end:
                crc = struct.unpack_from("<L", data, start)[0]
                found = struct.unpack_from(size_format, data, start + 4)
                if crc == info.CRC and found == (info.compress_size, info.file_size):
                    sizes.add(end)
    return sizes


def check_layout(archive, file):
    """Each local entry must start where the one before it ends."""
    entries = sorted(archive.infolist(), key=lambda info: info.header_offset)
    ends = [info.header_offset for info in entries[1:]] + [archive.start_dir]
    position = 0
    for info, end in zip(entries, ends):
        name = info.orig_filename
        if info.header_offset != position:
            raise Refused(f"The app ZIP has data it doesn't list before {name!r}.")
        file.seek(position)
        header = file.read(LOCAL_HEADER.size)
        if len(header) != LOCAL_HEADER.size or header[:4] != LOCAL_SIGNATURE:
            raise Refused(f"The app ZIP has no local header for {name!r}.")
        fields = LOCAL_HEADER.unpack(header)
        position += LOCAL_HEADER.size + fields[10] + fields[11] + info.compress_size
        if info.flag_bits & USES_DESCRIPTOR and end - position in descriptor_sizes(file, info, position):
            position = end
        if position != end:
            raise Refused(f"The app ZIP has data it doesn't list after {name!r}.")


def check(path):
    with open(path, "rb") as file, zipfile.ZipFile(file) as archive:
        entries = archive.infolist()
        if not entries:
            raise Refused("The app ZIP is empty.")
        for info in entries:
            check_entry(info)
        check_layout(archive, file)
        for info in entries:
            # Opening checks the local header's name, reading checks the CRC.
            with archive.open(info) as member:
                while member.read(1 << 20):
                    pass
    return len(entries)


def main(arguments):
    if len(arguments) != 1:
        print("Usage: check-macos-app-zip.py ADHOC_ZIP", file=sys.stderr)
        return 2
    try:
        count = check(arguments[0])
    except Refused as error:
        print(error, file=sys.stderr)
        return 1
    except Exception as error:  # noqa: BLE001 - any failure to read refuses
        print(f"The app ZIP can't be read: {error}", file=sys.stderr)
        return 1
    print(f"The app ZIP holds only files and folders inside it ({count} entries).")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
