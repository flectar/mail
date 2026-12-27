#!/usr/bin/env python3
"""Exercise the script that links the app with its used functions first, on
small programs."""

import contextlib
import importlib.util
import io
import os
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().parent / "link-in-order.py"
spec = importlib.util.spec_from_file_location("link_in_order", SCRIPT)
link_in_order = importlib.util.module_from_spec(spec)
spec.loader.exec_module(link_in_order)

# It prints where its functions are, so a stripped one can be asked too.
PROGRAM = """
#[inline(never)]
fn one(n: usize) -> usize { std::hint::black_box(n) + 1 }
#[inline(never)]
fn two(n: usize) -> usize { std::hint::black_box(n) + 2 }
#[inline(never)]
fn three(n: usize) -> usize { std::hint::black_box(n) + 3 }
fn main() {
    for (name, function) in [("one", one as fn(usize) -> usize), ("two", two), ("three", three)] {
        println!("{name} {}", function as *const () as usize + function(0) * 0);
    }
}
"""

# A crate that another one repeats, as generic code is repeated in each crate
# that uses it.
REPEATED = """
pub static NAMED: [&str; 2] = ["one", "two"];
#[inline(never)]
pub fn named() -> usize { NAMED.as_ptr() as usize }
#[inline(never)]
pub fn unnamed(n: usize) -> usize { ["three", "four"][std::hint::black_box(n) & 1].len() }
#[inline(never)]
pub fn table() -> &'static [&'static str; 2] { &["five", "six"] }
"""

COMPARED = """
fn main() {
    println!("{}", first::unnamed as *const () as usize == second::unnamed as *const () as usize);
    println!("{}", std::ptr::eq(first::table(), second::table()));
    println!("{}", first::named() == second::named());
    assert_eq!(first::unnamed(0) + second::unnamed(1), 9);
}
"""

# It has 2 MiB of code between the marks, as much as a launch at least needs.
MARKED = """
std::arch::global_asm!(
    ".pushsection .text.between,\\"ax\\",%progbits",
    ".globl between", ".type between, %function",
    "between:", ".fill 0x200000, 1, 0xa5", ".size between, 0x200000", ".popsection",
);
unsafe extern "C" { fn between(); }
#[unsafe(no_mangle)]
extern "C" fn flectar_launch_code_start() -> u8 { 1 }
#[unsafe(no_mangle)]
extern "C" fn flectar_launch_code_end() -> u8 { 2 }
fn main() {
    println!("{:?}", [flectar_launch_code_start as *const (), between as *const (), flectar_launch_code_end as *const ()]);
}
"""

RECORDING = """
ob=(1) /usr/lib/libc.so.6
fn=(1) malloc
ob=(2) /work/target/release/flectar-mail
fn=(2) main
cob=(1)
cfn=(1)
cfn=(3) only_called
fn=(4) _RNvCs9ZJTODg2teD_3app3run'2
ob=(1)
fn=(5) free
ob=(2)
fn=(2)
fn=(6) 0x00000000004a1b20
"""


class NameTests(unittest.TestCase):
    def test_a_function_has_the_same_name_in_every_build(self):
        # Another compiler's hashes have another length, which moves what the
        # name refers back to. Impl blocks before it can come and go.
        self.assertEqual(
            link_in_order.stable_name(
                "_RNvXs1i_NtCsiNekjdl96nZ_4core3fmtReNtB6_7Display3fmtCs9ZJTODg2teD_3app.llvm.7320540763887987306"
            ),
            link_in_order.stable_name("_RNvXs_NtCs5Seity_4core3fmtReNtB2_7Display3fmtCshdRfnjVWU8l_3app"),
        )
        self.assertEqual(link_in_order.stable_name("parserDoubleLinkSelect.part.0"), "parserDoubleLinkSelect")
        self.assertEqual(link_in_order.stable_name("sqlite3_step"), "sqlite3_step")

    def test_the_listed_functions_come_in_the_order_of_the_list(self):
        names = ["a", "b", "c", "c.cold", "d"]
        self.assertEqual(link_in_order.in_order(names, ["d", "gone", "c", "a"]), (["d", "c", "c.cold", "a"], 3))

    def test_a_renumbered_element_is_still_found(self):
        def init(number):
            return f"_RNvMs_NtC3app24slint_generatedAppWindow20InnerMailView_root_{number}init"

        names = [init(113), "_RNvC3app4main", init(12), "_RNvC3app5other2"]
        used = [link_in_order.stable_name(name) for name in (init(12), init(114), "_RNvC3app5other3")]
        self.assertEqual(link_in_order.in_order(names, used), ([init(12), init(113)], 1))

    def test_what_a_later_function_shares_is_not_let_go(self):
        start, only, end = link_in_order.START, link_in_order.ONLY_END, link_in_order.END
        front = [start, "a", "b", "c", only, "d", end, "e"]
        addresses = {name: {number} for number, name in enumerate(front)}
        self.assertEqual(link_in_order.without_shared(front, addresses), front)
        # LLD made one function of "a" and "e", and "c" is there twice.
        addresses["a"] = addresses["e"]
        addresses["c"] = {90, *addresses["d"]}
        kept = [start, "b", only, "a", "c", "d", end, "e"]
        self.assertEqual(link_in_order.without_shared(front, addresses), kept)
        old = [name for name in front if name != only]
        self.assertEqual(link_in_order.without_shared(old, addresses), old)

    def test_the_app_has_the_functions_around_those_of_a_launch(self):
        source = (SCRIPT.parent.parent / "src/launch_code.rs").read_text()
        used = link_in_order.USED_FUNCTIONS.read_text().split()
        self.assertEqual(used[0], link_in_order.START)
        self.assertIn(link_in_order.END, used)
        for mark in (link_in_order.START, link_in_order.ONLY_END, link_in_order.END):
            self.assertIn(f"fn {mark}()", source)
        # A list from before this mark lacks it, and the app keeps everything.
        if link_in_order.ONLY_END in used:
            self.assertLess(used.index(link_in_order.ONLY_END), used.index(link_in_order.END))

    def test_the_list_holds_the_functions_of_the_app_that_ran(self):
        with tempfile.TemporaryDirectory() as directory:
            launch, mail = Path(directory, "launch"), Path(directory, "mail")
            command = [sys.executable, SCRIPT, "--list", launch, "--", mail]
            launch.write_text(RECORDING)
            mail.write_text(RECORDING.replace("3app3run", "3app4read"))
            listed = subprocess.run(command, check=True, capture_output=True, text=True).stdout.split()
            # Mail uses `main` as well, so it stays in memory.
            marks = link_in_order.START, link_in_order.ONLY_END, link_in_order.END
            self.assertEqual(listed, [marks[0], "_RNvC3app3run", marks[1], "main", marks[2], "_RNvC3app4read"])
            # Valgrind makes the names readable unless it's told not to.
            readable = Path(directory, "readable")
            readable.write_text(RECORDING.replace("_RNvCs9ZJTODg2teD_3app3run", "app::run"))
            for given in [readable, "--", mail], [launch, "--", readable], [launch]:
                failed = subprocess.run([*command[:3], *given], capture_output=True, text=True)
                self.assertEqual((failed.returncode, failed.stdout), (1, ""))
                self.assertIn("--demangle=no", failed.stderr)


class LinkTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        # Any name a folder can have works.
        self.root = Path(directory.name, "a, b")
        self.output = self.root / "out"
        self.output.mkdir(parents=True)
        self.script = self.root / "scripts/link-in-order.py"
        self.script.parent.mkdir()
        shutil.copy(SCRIPT, self.script)
        self.used = self.root / "packaging/linux/used-functions.txt"
        self.used.parent.mkdir(parents=True)
        self.source = self.root / "program.rs"
        self.source.write_text(PROGRAM)

    def build(self, *options):
        """Compile the program and return its functions as they lie in it."""
        program = self.output / "program"
        command = ["rustc", "-O", "-A", "linker_messages", *options, "-o", program, self.source]
        subprocess.run(command, check=True)
        self.assertEqual([file.name for file in self.output.iterdir()], ["program"])
        lines = subprocess.run([program], check=True, capture_output=True, text=True).stdout.splitlines()
        places = {name: int(address) for name, address in map(str.split, lines)}
        return sorted(places, key=places.get), list(link_in_order.functions(program))

    def test_the_used_functions_are_linked_in_the_order_of_the_list(self):
        usual, names = self.build()
        wanted = usual[::-1]
        self.used.write_text(
            "\n".join(link_in_order.stable_name(name) for word in wanted for name in names if name.endswith(word))
        )
        self.assertEqual(len(self.used.read_text().split()), 3)
        self.assertEqual(self.build("-C", f"linker={self.script}")[0], wanted)
        # Stripped, as the packages have it.
        self.assertEqual(self.build("-C", f"linker={self.script}", "-C", "strip=symbols"), (wanted, []))
        # As on arm64, where Rust doesn't ask for an LLD.
        if platform.machine() == "x86_64":
            options = ("-C", f"linker={self.script}", "-C", "linker-features=-lld")
            self.assertEqual(self.build(*options)[0], wanted)

    def test_what_is_equal_is_kept_once_but_statics_stay_apart(self):
        options = ["-O", "-C", "codegen-units=1", "-C", "symbol-mangling-version=v0"]
        crates = []
        for name in "first", "second":
            library = self.root / f"lib{name}.rlib"
            source = self.root / f"{name}.rs"
            source.write_text(REPEATED)
            subprocess.run(["rustc", *options, "--crate-type=rlib", "-o", library, source], check=True)
            crates += ["--extern", f"{name}={library}"]
        self.source.write_text(COMPARED)
        self.used.write_text("main")
        program = self.output / "program"
        linker = ["-C", "lto=thin", "-C", f"linker={self.script}", "-A", "linker_messages"]
        subprocess.run(["rustc", *options, *crates, *linker, "-o", program, self.source], check=True)
        said = subprocess.run([program], check=True, capture_output=True, text=True).stdout.split()
        self.assertEqual(said, ["true", "true", "false"])

    def test_an_appimage_can_tell_where_the_code_of_a_launch_is(self):
        spec = importlib.util.spec_from_file_location("linux_elf", SCRIPT.parent / "linux-elf.py")
        linux_elf = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(linux_elf)
        self.source.write_text(MARKED)
        program = self.output / "program"
        options = ["rustc", "--edition=2024", "-O", "-C", "strip=symbols", "-C", f"linker={self.script}"]
        for used, parts in ([link_in_order.START, "between", link_in_order.END], 3), ([link_in_order.END], 2):
            self.used.write_text("\n".join(used))
            subprocess.run([*options, "-o", program, self.source], check=True, capture_output=True)
            subprocess.run([program], check=True, capture_output=True)
            data, listed = program.read_bytes(), linux_elf.read_ahead(program)
            self.assertEqual(len(listed), parts)
            self.assertEqual(listed[0][0], 0)
            self.assertLessEqual(listed[1][0] + listed[1][1], len(data))
            if parts == 3:
                start, length = listed[2]
                self.assertIn(b"\xa5" * 0x200000, data[start : start + length])
                self.assertLess(length, 0x200000 + 4096)

        # In a build with symbols, what patchelf moves lands behind them.
        subprocess.run([*options, "-C", "strip=none", "-o", program, self.source], check=True, capture_output=True)
        data, listed = bytearray(program.read_bytes()), linux_elf.read_ahead(program)
        table = struct.unpack_from("<Q", data, 40)[0]
        size, count, names = struct.unpack_from("<HHH", data, 58)
        headers = [table + size * number for number in range(count)]
        names = struct.unpack_from("<Q", data, headers[names] + 24)[0]
        moved = next(at for at in headers if data[names + struct.unpack_from("<I", data, at)[0] :].startswith(b".comment\0"))
        struct.pack_into("<Q", data, moved + 8, linux_elf.SHF_ALLOC)
        struct.pack_into("<QQ", data, moved + 24, len(data) + 100_000, 64)
        program.write_bytes(data + bytes(100_064))
        self.assertEqual(linux_elf.read_ahead(program), [*listed[:2], (len(data) + 100_000, 64), *listed[2:]])

    def test_ci_asks_for_a_new_list_and_fails_once_half_of_it_is_gone(self):
        words, names = self.build()
        used = [link_in_order.stable_name(name) for word in words for name in names if name.endswith(word)]
        command = ["rustc", "-O", "-C", f"linker={self.script}", "-o", self.output / "program", self.source]
        summary = self.root / "summary.md"
        ci = {"GITHUB_ACTIONS": "true", "GITHUB_STEP_SUMMARY": str(summary)}
        for gone, where, status, asks in (0, ci, 0, False), (1, ci, 0, True), (4, ci, 1, True), (4, {}, 0, False):
            self.used.write_text("\n".join([*used, *(f"gone{number}" for number in range(gone))]))
            summary.write_text("")
            environment = {name: value for name, value in os.environ.items() if not name.startswith("GITHUB_")} | where
            built = subprocess.run(command, env=environment, capture_output=True, text=True)
            self.assertEqual(built.returncode, status, built.stderr)
            self.assertIn(f"3 of the {3 + gone} listed", built.stderr)
            self.assertEqual("needs a new list" in summary.read_text(), asks)

    def test_without_an_lld_the_program_is_linked_as_usual(self):
        source, program = self.root / "program.c", self.output / "program"
        source.write_text("int main(void) { return 7; }")
        with mock.patch.object(link_in_order.shutil, "which", return_value=None):
            with contextlib.redirect_stderr(io.StringIO()) as said:
                self.assertEqual(link_in_order.link([str(source), "-o", str(program)]), 0)
        self.assertIn("usual order", said.getvalue())
        self.assertEqual(subprocess.run([program]).returncode, 7)

    def test_a_failed_link_stays_a_failure(self):
        options = ["-C", f"linker={self.script}", "-C", "link-arg=-lno_such_library"]
        failed = subprocess.run(
            ["rustc", *options, "-o", self.output / "program", self.source], capture_output=True, text=True
        )
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("no_such_library", failed.stderr)
        self.assertFalse([left for left in self.output.iterdir() if left.is_dir()])


if __name__ == "__main__":
    unittest.main()
