#!/usr/bin/env python3
"""Check check-macos-app-zip.py against crafted ZIPs."""

import contextlib
import importlib.util
import io
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
import zlib

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
CHECKER = SCRIPTS / "check-macos-app-zip.py"
spec = importlib.util.spec_from_file_location("check_app_zip", CHECKER)
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)

APP = "Flectar Mail.app/"


def entry(name, mode, system=3):
    info = zipfile.ZipInfo(name)
    info.create_system = system
    info.external_attr = mode << 16
    if stat.S_ISDIR(mode):
        info.external_attr |= 0x10
    return info


class CheckTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)

    def app_zip(self, *extra, name="app.zip", stream=False):
        """An app-like ZIP, as ditto lays one out, plus the extra entries."""
        path = self.root / name
        entries = [
            (entry(APP, stat.S_IFDIR | 0o755), b""),
            (entry(APP + "Contents/", stat.S_IFDIR | 0o755), b""),
            (entry(APP + "Contents/Info.plist", stat.S_IFREG | 0o644), b"<plist/>"),
            (entry(APP + "Contents/MacOS/flectar-mail", stat.S_IFREG | 0o755), b"\xcf\xfa\xed\xfe" * 4096),
            (entry("__MACOSX/Flectar Mail.app/._Contents", stat.S_IFREG | 0o644), b"\0\5\26\7"),
            *extra,
        ]
        with open(path, "wb") as raw:
            # A pipe can't seek, so zipfile writes data descriptors, as a
            # streaming archiver does.
            target = Unseekable(raw) if stream else raw
            with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as archive:
                for info, data in entries:
                    info.compress_type = zipfile.ZIP_DEFLATED
                    archive.writestr(info, data)
        return path

    def run_checker(self, path):
        return subprocess.run([sys.executable, "-I", str(CHECKER), str(path)],
                              capture_output=True, text=True)

    def assert_refused(self, path, words):
        result = self.run_checker(path)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(words, result.stderr)
        self.assertEqual(len(result.stderr.strip().splitlines()), 1, result.stderr)

    def test_an_app_like_zip_passes(self):
        result = self.run_checker(self.app_zip())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("only files and folders", result.stdout)

    def test_data_descriptors_pass(self):
        path = self.app_zip(stream=True)
        with zipfile.ZipFile(path) as archive:
            self.assertTrue(all(info.flag_bits & 8 for info in archive.infolist()))
        self.assertEqual(self.run_checker(path).returncode, 0)

    def test_an_entry_without_a_type_counts_as_a_file(self):
        path = self.app_zip((entry(APP + "Contents/Resources/plain", 0, system=0), b"data"))
        self.assertEqual(self.run_checker(path).returncode, 0)

    def test_a_link_is_refused(self):
        link = entry(APP + "Contents/Resources/escape", stat.S_IFLNK | 0o777)
        self.assert_refused(self.app_zip((link, b"/usr/local/bin")), "escape")

    def test_a_link_is_refused_whatever_system_made_it(self):
        link = entry(APP + "Contents/Resources/escape", stat.S_IFLNK | 0o777, system=0)
        self.assert_refused(self.app_zip((link, b"/tmp")), "not a file or a folder")

    def test_a_fifo_is_refused(self):
        fifo = entry(APP + "Contents/Resources/pipe", stat.S_IFIFO | 0o644)
        self.assert_refused(self.app_zip((fifo, b"")), "not a file or a folder")

    def test_an_absolute_path_is_refused(self):
        absolute = entry("/tmp/scripts/sign-macos-app.sh", stat.S_IFREG | 0o755)
        self.assert_refused(self.app_zip((absolute, b"#!/bin/sh\n")), "absolute path")

    def test_a_parent_path_is_refused(self):
        parent = entry(APP + "../../scripts/sign-macos-app.sh", stat.S_IFREG | 0o755)
        self.assert_refused(self.app_zip((parent, b"#!/bin/sh\n")), "out of its folder")

    def test_a_backslash_parent_path_is_refused(self):
        parent = entry("Flectar Mail.app\\..\\..\\scripts\\x.sh", stat.S_IFREG | 0o755)
        self.assert_refused(self.app_zip((parent, b"#!/bin/sh\n")), "out of its folder")

    def test_a_name_cut_by_a_null_byte_is_refused(self):
        # zipfile cuts the name it writes at a null byte, so put it in after.
        path = self.app_zip((entry(APP + "Contents/a#/../../x", stat.S_IFREG | 0o644), b"x"))
        data = path.read_bytes()
        self.assertEqual(data.count(b"a#/"), 2)
        path.write_bytes(data.replace(b"a#/", b"a\0/"))
        self.assert_refused(path, "unusable name")

    def test_a_corrupt_file_is_refused(self):
        path = self.root / "corrupt.zip"
        path.write_bytes(b"PK\x03\x04 this is not a ZIP")
        self.assert_refused(path, "can't be read")

    def test_a_missing_file_is_refused(self):
        self.assert_refused(self.root / "missing.zip", "can't be read")

    def test_a_bad_crc_is_refused(self):
        path = self.app_zip()
        data = bytearray(path.read_bytes())
        with zipfile.ZipFile(path) as archive:
            info = archive.getinfo(APP + "Contents/MacOS/flectar-mail")
        # Flip a byte in the middle of the compressed data.
        data[info.header_offset + 30 + len(info.filename.encode()) + info.compress_size // 2] ^= 0xFF
        path.write_bytes(bytes(data))
        self.assert_refused(path, "can't be read")

    def test_a_local_name_that_differs_is_refused(self):
        path = self.app_zip()
        data = path.read_bytes()
        offset = data.index(b"Contents/Info.plist")
        # Only the local header's copy of the name changes.
        path.write_bytes(data[:offset] + b"Contents/Info.plisx" + data[offset + 19:])
        self.assert_refused(path, "can't be read")

    def test_an_entry_hidden_from_the_directory_is_refused(self):
        hidden = self.root / "hidden.zip"
        with zipfile.ZipFile(hidden, "w") as archive:
            archive.writestr(entry("x", stat.S_IFLNK | 0o777), b"/tmp")
        local = hidden.read_bytes()[:hidden.read_bytes().index(b"PK\x01\x02")]
        clean = self.app_zip().read_bytes()
        # The link's local entry sits before the clean ZIP, which zipfile
        # tolerates as prepended data with every offset moved by its size.
        path = self.root / "prefixed.zip"
        path.write_bytes(local + clean)
        with zipfile.ZipFile(path) as archive:
            self.assertNotIn("x", archive.namelist())
        self.assert_refused(path, "doesn't list")

    def raw_zip(self, name, data, payload, method=0, local_size=None):
        """One entry whose stored bytes are payload, as listed by the directory."""
        encoded = name.encode()
        size = len(payload) if local_size is None else local_size
        local = struct.pack("<4s2B4HL2L2H", b"PK\x03\x04", 20, 0, 0, method, 0, 0x21,
                            zlib.crc32(data), size, len(data), len(encoded), 0) + encoded + payload
        directory = struct.pack("<4s4B4HL2L5H2L", b"PK\x01\x02", 20, 3, 20, 0, 0, method, 0, 0x21,
                                zlib.crc32(data), len(payload), len(data), len(encoded), 0, 0, 0, 0,
                                (stat.S_IFREG | 0o644) << 16, 0) + encoded
        end = struct.pack("<4s4H2LH", b"PK\x05\x06", 0, 0, 1, 1, len(directory), len(local), 0)
        path = self.root / "raw.zip"
        path.write_bytes(local + directory + end)
        return path

    def smuggled(self):
        # A local entry a reader walking the local headers would unpack.
        data = b"#!/bin/sh\n"
        name = b"../../scripts/x.sh"
        return struct.pack("<4s2B4HL2L2H", b"PK\x03\x04", 20, 0, 0, 0, 0, 0x21, zlib.crc32(data),
                           len(data), len(data), len(name), 0) + name + data

    def test_a_local_size_that_differs_is_refused(self):
        data = b"<plist/>"
        path = self.raw_zip(APP + "Contents/Info.plist", data, data + self.smuggled(), local_size=len(data))
        self.assert_refused(path, "doesn't match")

    def test_data_after_the_stored_size_is_refused(self):
        data = b"<plist/>"
        path = self.raw_zip(APP + "Contents/Info.plist", data, data + self.smuggled())
        self.assert_refused(path, "doesn't list")

    def test_data_after_the_deflate_stream_is_refused(self):
        data = b"<plist/>"
        compressor = zlib.compressobj(9, zlib.DEFLATED, -zlib.MAX_WBITS)
        stream = compressor.compress(data) + compressor.flush()
        path = self.raw_zip(APP + "Contents/Info.plist", data, stream + self.smuggled(), method=8)
        self.assert_refused(path, "doesn't list")

    def test_a_zip64_entry_passes(self):
        path = self.root / "zip64.zip"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            with archive.open(entry(APP + "Contents/big", stat.S_IFREG | 0o644), "w", force_zip64=True) as member:
                member.write(b"x" * 100000)
        self.assertEqual(self.run_checker(path).returncode, 0, self.run_checker(path).stderr)

    def test_an_empty_zip_is_refused(self):
        path = self.root / "empty.zip"
        zipfile.ZipFile(path, "w").close()
        self.assert_refused(path, "empty")

    def test_main_needs_one_argument(self):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(checker.main([]), 2)


class Unseekable:
    def __init__(self, raw):
        self.raw = raw

    def write(self, data):
        return self.raw.write(data)

    def flush(self):
        self.raw.flush()

    def tell(self):
        raise OSError("not seekable")

    def seek(self, *arguments):
        raise OSError("not seekable")


if __name__ == "__main__":
    unittest.main()
