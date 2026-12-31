#!/usr/bin/env python3
"""Tests platform/thread-keys/thread_keys.c with the host's C compiler.

With an argument it also says how long a read takes.
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

PLATFORM = Path(__file__).resolve().parents[1] / "platform"
SOURCE = PLATFORM / "thread-keys"
CALLS = re.findall(r'"(pthread_\w+)"', (SOURCE / "link.rs").read_text(encoding="utf-8"))


class ThreadKeys(unittest.TestCase):
    def run_test(self, *flags):
        with tempfile.TemporaryDirectory() as directory:
            program = Path(directory) / "test"
            subprocess.run(
                ["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-g", *flags,
                 *(f"-Wl,--wrap={call}" for call in CALLS),
                 "-o", program, SOURCE / "test.c", SOURCE / "thread_keys.c", "-pthread"],
                check=True)
            result = subprocess.run([program, *sys.argv[1:]], capture_output=True, text=True)
            self.assertEqual((result.returncode, result.stderr), (0, ""))
            self.assertTrue(result.stdout.endswith("ok\n"))
            print(result.stdout, end="")

    def test_as_built(self):
        self.run_test("-O2")

    def test_for_misused_memory(self):
        self.run_test("-O1", "-fsanitize=address,undefined", "-fno-sanitize-recover")

    def test_for_races(self):
        # With clang 19 as cc, ThreadSanitizer itself crashes here. It does so in
        # any program that sets a plain key again in all four rounds.
        self.run_test("-O1", "-fsanitize=thread")

    def test_the_build_wraps_what_the_file_replaces(self):
        source = (SOURCE / "thread_keys.c").read_text(encoding="utf-8")
        self.assertEqual(sorted(CALLS), sorted(re.findall(r"^\S.*__wrap_(\w+)\(", source, re.M)))


if __name__ == "__main__":
    unittest.main(argv=sys.argv[:1])
