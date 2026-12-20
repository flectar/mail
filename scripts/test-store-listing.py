#!/usr/bin/env python3
"""Exercise the store listing check against listings Play Console or App Store
Connect would refuse."""

import importlib.util
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("listing", SCRIPTS / "check-store-listing.py")
listing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(listing)


def png(path, width, height, color):
    # The check reads only the header, so the image data can stay empty.
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, color, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(b""))
                     + chunk(b"IEND", b""))


class StoreListingTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.locale = self.root / listing.METADATA / "en-US"
        self.locale.mkdir(parents=True)
        (self.locale / "title.txt").write_text("Flectar Mail\n")
        (self.locale / "short_description.txt").write_text("Email, calendars and contacts\n")
        (self.locale / "full_description.txt").write_text("A fast, native home for your email.\n")
        png(self.locale / "images/icon.png", 512, 512, 6)
        png(self.locale / "images/featureGraphic.png", 1024, 500, 2)
        for number in (1, 2, 3):
            png(self.locale / f"images/phoneScreenshots/{number}.png", 1080, 1920, 2)
        png(self.locale / "images/phoneScreenshots/4.png", 1920, 1080, 2)
        self.ios = self.root / listing.APP_STORE / "en-US"
        self.ios.mkdir(parents=True)
        (self.ios / "name.txt").write_text("Flectar Mail\n")
        (self.ios / "subtitle.txt").write_text("Email, calendars and contacts\n")
        (self.ios / "description.txt").write_text("A fast, native home for your email.\n")
        (self.ios / "keywords.txt").write_text("inbox,imap,open source\n")
        png(self.ios / "screenshots/iphone-6.9/1-inbox.png", 1320, 2868, 2)
        png(self.ios / "screenshots/iphone-6.3/1-inbox.png", 1206, 2622, 2)
        png(self.ios / "screenshots/ipad-13/1-inbox.png", 2752, 2064, 2)

    def problems(self):
        return "\n".join(listing.check(self.root))

    def test_complete_listing_passes(self):
        (self.locale / "changelogs").mkdir()
        (self.locale / "changelogs/1001001.txt").write_text("First beta.\n")
        translated = self.root / listing.METADATA / "es-ES"
        translated.mkdir()
        (translated / "short_description.txt").write_text("Correo, calendarios y contactos\n")
        (self.ios / "promotional_text.txt").write_text("Fast and private.\n")
        (self.ios / "release_notes.txt").write_text("Bug fixes.\n")
        translated = self.root / listing.APP_STORE / "zh-Hans"
        translated.mkdir()
        (translated / "subtitle.txt").write_text("邮件、日历和联系人\n")
        self.assertEqual(self.problems(), "")

    def test_text_limits(self):
        for name, limit in listing.TEXTS.items():
            with self.subTest(name=name):
                original = (self.locale / name).read_text()
                (self.locale / name).write_text("x" * limit + "\n")
                self.assertEqual(self.problems(), "")
                (self.locale / name).write_text("x" * (limit + 1) + "\n")
                self.assertIn(f"{limit + 1} characters, more than {limit}", self.problems())
                (self.locale / name).write_text("")
                self.assertIn("is empty", self.problems())
                (self.locale / name).write_text(original)
        (self.locale / "changelogs").mkdir()
        (self.locale / "changelogs/1001001.txt").write_text("x" * 501)
        self.assertIn("more than 500", self.problems())
        (self.locale / "changelogs/1001001.txt").unlink()
        (self.locale / "changelogs/beta.txt").write_text("Notes")
        self.assertIn("named after a version code", self.problems())

    def test_images_play_would_refuse(self):
        for path, width, height, color, expected in (
            ("images/icon.png", 512, 512, 2, "color type 6"),
            ("images/icon.png", 1024, 1024, 6, "expected 512x512"),
            ("images/featureGraphic.png", 1024, 500, 6, "color type 2"),
            ("images/phoneScreenshots/1.png", 1080, 1920, 6, "without alpha"),
            ("images/phoneScreenshots/1.png", 720, 1280, 2, "must be 9:16 or 16:9"),
            ("images/phoneScreenshots/1.png", 1080, 2400, 2, "must be 9:16 or 16:9"),
            ("images/phoneScreenshots/1.png", 2400, 1080, 2, "must be 9:16 or 16:9"),
            ("images/phoneScreenshots/1.png", 2250, 4000, 2, "must be 9:16 or 16:9"),
        ):
            with self.subTest(path=path, size=(width, height), color=color):
                original = (self.locale / path).read_bytes()
                png(self.locale / path, width, height, color)
                self.assertIn(expected, self.problems())
                (self.locale / path).write_bytes(original)
        self.assertEqual(self.problems(), "")

    def test_screenshot_count_and_unknown_files(self):
        (self.locale / "images/phoneScreenshots/2.png").unlink()
        self.assertIn("has 3 screenshots", self.problems())
        for number in range(2, 10):
            png(self.locale / f"images/phoneScreenshots/{number}.png", 1080, 1920, 2)
        self.assertIn("has 9 screenshots", self.problems())
        for number in (9, 8):
            (self.locale / f"images/phoneScreenshots/{number}.png").unlink()
        self.assertEqual(self.problems(), "")
        png(self.locale / "images/featuregraphic.png", 1024, 500, 2)
        (self.locale / "description.txt").write_text("Typo")
        problems = self.problems()
        self.assertIn("featuregraphic.png is not a Play listing image", problems)
        self.assertIn("description.txt is not part of a store listing", problems)

    def test_default_language_is_required(self):
        (self.locale / "title.txt").unlink()
        self.assertIn("title.txt is missing", self.problems())
        self.locale.rename(self.locale.with_name("en_US"))
        self.assertIn("has no en-US listing", self.problems())


    def test_app_store_text_limits(self):
        for name, limit in listing.APP_STORE_TEXTS.items():
            with self.subTest(name=name):
                path = self.ios / name
                original = path.read_text() if path.exists() else None
                path.write_text("x" * limit + "\n")
                self.assertEqual(self.problems(), "")
                path.write_text("x" * (limit + 1) + "\n")
                self.assertIn(f"{limit + 1} characters, more than {limit}", self.problems())
                if original is None:
                    path.unlink()
                else:
                    path.write_text(original)
        (self.ios / "name.txt").write_text("F\n")
        self.assertIn("name.txt must have at least two characters", self.problems())
        (self.ios / "name.txt").write_text("Flectar Mail\n")
        self.assertEqual(self.problems(), "")

    def test_keywords(self):
        keywords = self.ios / "keywords.txt"
        for value, expected in (
            ("a" * 100, ""),
            ("a" * 101, "has 101 bytes, more than 100"),
            # The App Store counts bytes, so a letter outside ASCII takes two.
            ("é" * 50, ""),
            ("é" * 51, "has 102 bytes, more than 100"),
            ("inbox,ui,imap", "longer than two characters"),
            ("inbox,,imap", "longer than two characters"),
            ("inbox, imap", "with commas alone"),
            ("inbox,mail,imap", "repeats the app's name (mail)"),
            ("inbox,Flectar", "repeats the app's name (Flectar)"),
        ):
            with self.subTest(value=value):
                keywords.write_text(value + "\n")
                problems = self.problems()
                if expected:
                    self.assertIn(expected, problems)
                else:
                    self.assertEqual(problems, "")

    def test_app_store_screenshots(self):
        shots = self.ios / "screenshots"
        for path, width, height, color, expected in (
            ("iphone-6.9/1-inbox.png", 1320, 2868, 6, "without alpha"),
            ("iphone-6.9/1-inbox.png", 1206, 2622, 2, "this display takes 1260x2736, 1290x2796, 1320x2868"),
            ("iphone-6.3/1-inbox.png", 1320, 2868, 2, "this display takes 1179x2556, 1206x2622"),
            ("ipad-13/1-inbox.png", 2048, 1536, 2, "this display takes 2048x2732, 2064x2752"),
        ):
            with self.subTest(path=path, size=(width, height), color=color):
                original = (shots / path).read_bytes()
                png(shots / path, width, height, color)
                self.assertIn(expected, self.problems())
                (shots / path).write_bytes(original)
        # Either way around.
        png(shots / "iphone-6.9/2-message.png", 2868, 1320, 2)
        png(shots / "ipad-13/2-calendar.png", 2064, 2752, 2)
        self.assertEqual(self.problems(), "")

    def test_app_store_screenshot_count_and_unknown_files(self):
        shots = self.ios / "screenshots"
        (shots / "ipad-13/1-inbox.png").unlink()
        self.assertIn("ipad-13 has 0 screenshots; the App Store takes one to ten", self.problems())
        for number in range(1, 12):
            png(shots / f"ipad-13/{number}.png", 2752, 2064, 2)
        self.assertIn("ipad-13 has 11 screenshots", self.problems())
        (shots / "ipad-13/11.png").unlink()
        self.assertEqual(self.problems(), "")
        png(shots / "iphone-6.5/1.png", 1284, 2778, 2)
        (shots / "iphone-6.9/2.jpg").write_bytes(b"")
        (self.ios / "description.text").write_text("Typo")
        problems = self.problems()
        self.assertIn("iphone-6.5 is not an App Store display", problems)
        self.assertIn("2.jpg must be a PNG", problems)
        self.assertIn("description.text is not part of an App Store listing", problems)

    def test_app_store_default_language_is_required(self):
        (self.ios / "keywords.txt").unlink()
        self.assertIn("keywords.txt is missing", self.problems())
        self.ios.rename(self.ios.with_name("en"))
        self.assertIn("has no en-US listing", self.problems())


if __name__ == "__main__":
    unittest.main()
