#!/usr/bin/env python3
"""Verify native ABI completeness, native methods, JNI exports and 16 KiB ELF load alignment."""
import argparse
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import zipfile


# The native methods each of the app's Java classes declares. ART looks them up
# by name only when they are first called, so a missing one fails at run time.
NATIVE_METHODS = {
    "FlectarActivity": (
        "nativeGoogleAuthorizationResult",
        "nativeMicrosoftRedirect",
        "nativeDocumentResult",
        "nativeDocumentsResult",
        "nativeDocumentRequestActive",
        "nativeSuspendPdfPreview",
        "nativeTrimMemory",
        "nativeResumed",
        "nativePaused",
        "nativeNotificationOpened",
        "nativeNotificationPermissionAnswered",
    ),
    "GoogleAuthorization": ("nativeResult",),
    "Incoming": ("nativeOpen",),
    "JoinActivity": ("nativeJoin",),
    "NetworkWatch": ("nativeChanged",),
    "MailCheckJob": ("nativeCheck", "nativeStop"),
    "NotificationActionReceiver": ("nativeRespond",),
    "QrScanner": ("nativeResult",),
    "ReminderReceiver": ("nativeRemind",),
}

NATIVE_ENTRY = "ANativeActivity_onCreate"
REQUIRED_EXPORTS = {
    NATIVE_ENTRY,
    *(f"Java_com_flectar_mail_{class_name}_{method}"
      for class_name, methods in NATIVE_METHODS.items() for method in methods),
}

# The app in Flectar Mail's own look and in the Material look. A process loads
# one of the two (FlectarApplication), so each has every export.
APP_LIBRARIES = ("libflectar_mail_android.so", "libflectar_mail_android_look.so")
# What NativeActivity starts, which passes the start on to the loaded one of
# those two (platform/android/entry.c).
ENTRY_LIBRARY = "libflectar_mail_entry.so"


def readelf(data, table):
    tool = os.environ.get("READELF") or shutil.which("llvm-readelf") or shutil.which("readelf")
    if not tool:
        raise ValueError("JNI verification requires llvm-readelf or readelf (or set READELF)")
    with tempfile.TemporaryDirectory(prefix="flectar-jni-") as directory:
        library = Path(directory) / "library.so"
        library.write_bytes(data)
        return subprocess.run(
            [tool, table, "--wide", str(library)],
            check=True, capture_output=True, text=True,
            env={**os.environ, "LC_ALL": "C"},
        ).stdout


def verify_exports(data, name, required):
    # Inspect the dynamic symbol table: strings or a debug symbol table do not
    # prove that ART can find these functions after release stripping/LTO.
    exported = set()
    for line in readelf(data, "--dyn-syms").splitlines():
        fields = line.split()
        if (len(fields) >= 8 and fields[3] == "FUNC"
                and fields[4] in {"GLOBAL", "WEAK"}
                and fields[5] in {"DEFAULT", "PROTECTED"} and fields[6] != "UND"):
            exported.add(fields[7])
    missing = required - exported
    if missing:
        raise ValueError(f"{name}: missing native exports: {', '.join(sorted(missing))}")


def verify_jni_exports(data, name):
    verify_exports(data, name, REQUIRED_EXPORTS)


def verify_soname(data, name):
    # The entry asks Android's loader which of the app's libraries is loaded,
    # by the names of their files. The loader knows a loaded library by its
    # SONAME, and rustc gives a library none unless asked.
    expected = name.rsplit("/", 1)[-1]
    found = re.search(r"\(SONAME\).*\[(.*)\]", readelf(data, "--dynamic"))
    if not found or found[1] != expected:
        raise ValueError(
            f"{name}: SONAME is {found[1] if found else 'missing'}, expected {expected}")


def verify_app_libraries(archive, abi):
    names = {library: f"lib/{abi}/{library}" for library in (*APP_LIBRARIES, ENTRY_LIBRARY)}
    missing = sorted(set(names.values()) - set(archive.namelist()))
    if missing:
        raise ValueError(f"{abi}: missing {', '.join(missing)}")
    for library, name in names.items():
        data = archive.read(name)
        verify_soname(data, name)
        if library == ENTRY_LIBRARY:
            verify_exports(data, name, {NATIVE_ENTRY})
        else:
            verify_jni_exports(data, name)


def dex_native_methods(data):
    """The native methods of the app's own classes in a DEX file, by class.

    https://source.android.com/docs/core/runtime/dex-format
    """
    if data[:4] != b"dex\n":
        raise ValueError("not a DEX file")
    strings, types, methods = (struct.unpack_from("<I", data, at)[0] for at in (60, 68, 92))
    class_count, classes = struct.unpack_from("<II", data, 96)
    at = 0

    def number():
        """The ULEB128 number at `at`, which moves on."""
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return value

    def string(index):
        nonlocal at
        at = struct.unpack_from("<I", data, strings + 4 * index)[0]
        number()  # its length in UTF-16
        return data[at:data.index(0, at)].decode("utf-8", "replace")

    found = {}
    for index in range(class_count):
        definition = classes + 32 * index
        type_index = struct.unpack_from("<I", data, definition)[0]
        members = struct.unpack_from("<I", data, definition + 24)[0]
        name = string(struct.unpack_from("<I", data, types + 4 * type_index)[0])
        if not members or not name.startswith("Lcom/flectar/mail/"):
            continue
        at = members
        fields, direct, virtual = number() + number(), number(), number()
        for _ in range(2 * fields):
            number()
        native = []
        for count in (direct, virtual):
            method = 0
            for _ in range(count):
                method += number()
                access = number()
                number()  # where its code is
                if access & 0x100:
                    native.append(method)
        for method in native:
            method_name = string(struct.unpack_from("<I", data, methods + 8 * method + 4)[0])
            found.setdefault(name[len("Lcom/flectar/mail/"):-1], set()).add(method_name)
    return found


def verify_native_methods(archive):
    # R8 takes out what no Java calls, and the native methods must match what
    # the libraries were checked for.
    found = {}
    for name in archive.namelist():
        if re.fullmatch(r"classes\d*\.dex", name):
            for class_name, methods in dex_native_methods(archive.read(name)).items():
                found.setdefault(class_name, set()).update(methods)
    listed = lambda classes: {f"{name}.{method}" for name in classes for method in classes[name]}
    if listed(found) != listed(NATIVE_METHODS):
        raise ValueError(
            "the package's Java declares other native methods than expected: "
            f"missing {sorted(listed(NATIVE_METHODS) - listed(found))}, "
            f"unexpected {sorted(listed(found) - listed(NATIVE_METHODS))}")


def verify_elf(data, name):
    if data[:6] != b"\x7fELF\x02\x01":
        raise ValueError(f"{name}: expected little-endian ELF64")
    offset = struct.unpack_from("<Q", data, 32)[0]
    entry_size, count = struct.unpack_from("<HH", data, 54)
    if entry_size < 56 or count == 0 or offset + count * entry_size > len(data):
        raise ValueError(f"{name}: invalid ELF program headers")
    loads = 0
    for i in range(count):
        entry = offset + i * entry_size
        if struct.unpack_from("<I", data, entry)[0] != 1:
            continue
        file_offset, address = struct.unpack_from("<QQ", data, entry + 8)
        alignment = struct.unpack_from("<Q", data, entry + 48)[0]
        if alignment < 16384 or file_offset % 16384 != address % 16384:
            raise ValueError(f"{name}: PT_LOAD is not aligned for 16 KiB Android pages")
        loads += 1
    if not loads:
        raise ValueError(f"{name}: missing ELF load segments")


def verify_apk(path):
    with zipfile.ZipFile(path) as archive:
        names = set(archive.namelist())
        app_libraries = sorted(name for name in names if name.endswith("/libflectar_mail_android.so"))
        if not app_libraries:
            raise ValueError("APK contains no Flectar native application")
        for app in app_libraries:
            abi = app.split("/")[1]
            pdfium = f"lib/{abi}/libpdfium.so"
            provenance = f"assets/licenses/PDFium/{abi}/pdfium-licenses/build.json"
            license_name = f"assets/licenses/PDFium/{abi}/pdfium-licenses/LICENSE"
            if not {pdfium, provenance, license_name} <= names:
                raise ValueError(f"{abi}: missing bundled PDFium runtime, provenance or license")
        for name in sorted(names):
            if name.startswith("lib/") and name.endswith(".so"):
                verify_elf(archive.read(name), name)
        for app in app_libraries:
            verify_app_libraries(archive, app.split("/")[1])
        verify_native_methods(archive)
    print("PASS: the Java declares every native method, and the native libraries include both "
          "looks with their JNI exports, PDFium and licenses, "
          "with 16 KiB ELF alignment")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk")
    verify_apk(parser.parse_args().apk)
