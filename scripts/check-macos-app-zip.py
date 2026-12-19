#!/usr/bin/env python3
"""Refuse an app ZIP that could write outside the folder it is unpacked in.

Usage: python3 -I scripts/check-macos-app-zip.py ADHOC_ZIP

sign-macos-release.sh unpacks the ZIP from the build job next to its keys
and scripts. The app holds only files and folders, so any other entry, such
as a link, and any absolute path or ".." is refused. The ZIP must also read
cleanly: every entry's local header matches the central directory, each
entry's data ends exactly where the directory says, the entries follow each
other with nothing hidden between or inside them, and every CRC is right. A
tool that reads the local headers in order then sees the same entries as one
that reads the directory.
"""

import stat
import struct
import sys
import zipfile
import zlib

LOCAL_HEADER = struct.Struct("<4s2B4HL2L2H")
LOCAL_SIGNATURE = b"PK\x03\x04"
DESCRIPTOR_SIGNATURE = b"PK\x07\x08"
USES_DESCRIPTOR = 1 << 3
ZIP64_SIZE = 0xFFFFFFFF
CHUNK = 1 << 20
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


def zip64_sizes(extra):
    """The compressed and full sizes in a local header's ZIP64 field."""
    while len(extra) >= 4:
        kind, length = struct.unpack_from("<HH", extra)
        if kind == 1 and length >= 16:
            full, compressed = struct.unpack_from("<QQ", extra, 4)
            return compressed, full
        extra = extra[4 + length:]
    return None


def check_data(file, info, start):
    """The data must end exactly where the directory says, with nothing after.

    zipfile stops reading a member at its full size or at the end of its
    deflate stream, so data hidden after either would pass its CRC check.
    """
    if info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
        raise Refused(f"The app ZIP compresses {info.orig_filename!r} in an unexpected way.")
    stream = zlib.decompressobj(-zlib.MAX_WBITS) if info.compress_type == zipfile.ZIP_DEFLATED else None
    file.seek(start)
    left, size, crc = info.compress_size, 0, 0
    while left:
        chunk = file.read(min(left, CHUNK))
        if not chunk:
            raise Refused(f"The app ZIP is cut short in {info.orig_filename!r}.")
        left -= len(chunk)
        if stream and stream.eof:
            raise Refused(f"The app ZIP has data it doesn't list in {info.orig_filename!r}.")
        while chunk:
            # Inflate at most a chunk at a time, so a small entry can't
            # expand into memory all at once.
            output = stream.decompress(chunk, CHUNK) if stream else chunk
            chunk = stream.unconsumed_tail if stream else b""
            size += len(output)
            if size > info.file_size:
                raise Refused(f"The app ZIP has data it doesn't list in {info.orig_filename!r}.")
            crc = zlib.crc32(output, crc)
    if stream:
        tail = stream.flush()
        size += len(tail)
        crc = zlib.crc32(tail, crc)
        if not stream.eof or stream.unused_data:
            raise Refused(f"The app ZIP has data it doesn't list in {info.orig_filename!r}.")
    if size != info.file_size or crc != info.CRC:
        raise Refused(f"The app ZIP has data it doesn't list in {info.orig_filename!r}.")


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
        data_start = position + LOCAL_HEADER.size + fields[10] + fields[11]
        if not info.flag_bits & USES_DESCRIPTOR:
            sizes = (fields[8], fields[9])
            if sizes == (ZIP64_SIZE, ZIP64_SIZE):
                sizes = zip64_sizes(file.read(fields[10] + fields[11])[fields[10]:])
            if fields[7] != info.CRC or sizes != (info.compress_size, info.file_size):
                raise Refused(f"The app ZIP's local header for {name!r} doesn't match its directory entry.")
        check_data(file, info, data_start)
        position = data_start + info.compress_size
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
