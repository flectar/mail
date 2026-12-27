#!/usr/bin/env python3
"""Stage desktop and mobile downloads with checksums."""

import hashlib
import importlib.util
import json
import os
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path


def _ios_release():
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("ios_release", Path(__file__).with_name("ios-release.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ios_release = _ios_release()


def prepare(source: Path, destination: Path, version: str, repository: str, date: str) -> str:
    """Stage the downloads and return the macOS signing for the release notes."""
    # Even if the Team ID and every signing secret disappear together, the
    # two ad-hoc builds must never become Flectar's release downloads.
    macos = macos_signing(source)
    if repository.casefold() == "flectar/mail" and macos != "developer-id":
        raise ValueError("Both macOS builds need Developer ID signing and notarization. See docs/macos-signing.md.")

    # build-deb.sh names the package by its Debian version, in which '~' sorts
    # previews before the final release. The download is named like the other
    # Linux packages instead, since GitHub lists a release's files by name and
    # a Debian-style name would sort it apart from them.
    deb_version = version.replace("-", "~", 1)
    # Each workflow artifact unpacks into source/<artifact name>.
    packages = (
        # (workflow artifact, package file, download name)
        ("flectar-mail-linux-x64", "flectar-mail.AppImage", f"flectar-mail-{version}-linux-x64.AppImage"),
        ("flectar-mail-linux-x64", f"flectar-mail_{deb_version}_amd64.deb", f"flectar-mail-{version}-linux-x64.deb"),
        ("flectar-mail-linux-arm64", "flectar-mail.AppImage", f"flectar-mail-{version}-linux-arm64.AppImage"),
        ("flectar-mail-linux-arm64", f"flectar-mail_{deb_version}_arm64.deb", f"flectar-mail-{version}-linux-arm64.deb"),
        ("flectar-mail-rpm-x64", "flectar-mail.rpm", f"flectar-mail-{version}-linux-x64.rpm"),
        ("flectar-mail-rpm-arm64", "flectar-mail.rpm", f"flectar-mail-{version}-linux-arm64.rpm"),
        ("flectar-mail-flatpak-x64", "flectar-mail.flatpak", f"flectar-mail-{version}-linux-x64.flatpak"),
        ("flectar-mail-flatpak-arm64", "flectar-mail.flatpak", f"flectar-mail-{version}-linux-arm64.flatpak"),
        ("flectar-mail-windows-x64", "flectar-mail-windows-x64.zip", f"flectar-mail-{version}-windows-x64.zip"),
        ("flectar-mail-windows-x64", "flectar-mail-windows-x64-setup.exe", f"flectar-mail-{version}-windows-x64-setup.exe"),
        ("flectar-mail-windows-arm64", "flectar-mail-windows-arm64.zip", f"flectar-mail-{version}-windows-arm64.zip"),
        ("flectar-mail-windows-arm64", "flectar-mail-windows-arm64-setup.exe", f"flectar-mail-{version}-windows-arm64-setup.exe"),
        ("flectar-mail-macos-arm64", "flectar-mail-macos-arm64.zip", f"flectar-mail-{version}-macos-arm64.zip"),
        ("flectar-mail-macos-arm64", "flectar-mail-macos-arm64.dmg", f"flectar-mail-{version}-macos-arm64.dmg"),
        ("flectar-mail-macos-x64", "flectar-mail-macos-x64.zip", f"flectar-mail-{version}-macos-x64.zip"),
        ("flectar-mail-macos-x64", "flectar-mail-macos-x64.dmg", f"flectar-mail-{version}-macos-x64.dmg"),
        ("flectar-mail-ios-arm64", "flectar-mail-ios-arm64.ipa", ios_release.ipa_name(version)),
        ("flectar-mail-android-signed-arm64", "flectar-mail.apk", f"flectar-mail-{version}-android-arm64.apk"),
    )
    # Validate every input before copying anything; unrelated benchmark files
    # are intentionally excluded from the public downloads.
    selected = []
    for artifact, name, output_name in packages:
        matches = list((source / artifact).rglob(name))
        if len(matches) != 1 or not matches[0].is_file() or matches[0].stat().st_size == 0:
            raise ValueError(f"Expected exactly one nonempty {artifact}/{name}, found {len(matches)}")
        selected.append((matches[0], output_name))
    # AltStore and SideStore read the newest IPA's description from the
    # latest release, at a fixed address (scripts/ios-release.py).
    ipa = next(path for path, name in selected if name == ios_release.ipa_name(version))
    altstore_source = json.dumps(ios_release.source(ipa, version, repository, date), indent=2, ensure_ascii=False)
    destination.mkdir()  # Refuse to mix new artifacts with a stale dist folder.
    for path, name in selected:
        shutil.copyfile(path, destination / name)
    (destination / ios_release.SOURCE_NAME).write_text(altstore_source + "\n", encoding="utf-8")
    checksums = []
    for output in sorted(destination.iterdir()):
        with output.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        checksums.append(f"{digest}  {output.name}\n")
    (destination / "SHA256SUMS").write_text("".join(checksums), encoding="utf-8")
    return macos


# What each macOS artifact's macos-signing.txt may say: package-macos.sh's
# ad-hoc build, or sign-macos-release.sh's Developer ID signed and notarized one.
MACOS_SIGNING = ("ad-hoc", "developer-id")


def macos_signing(source: Path) -> str:
    """How both macOS builds were signed; they must agree."""
    found = set()
    for artifact in ("flectar-mail-macos-arm64", "flectar-mail-macos-x64"):
        path = source / artifact / "macos-signing.txt"
        value = path.read_text(encoding="utf-8").strip() if path.is_file() else ""
        if value not in MACOS_SIGNING:
            raise ValueError(f"{artifact}/macos-signing.txt must say one of {', '.join(MACOS_SIGNING)}, not {value!r}")
        found.add(value)
    if len(found) != 1:
        raise ValueError("The macOS builds were signed in different ways: " + ", ".join(sorted(found)))
    return found.pop()


def release_notes(version: str, macos: str) -> str:
    android = (
        "An Android arm64 APK (Android 8.0+) is included. "
        "Starting with beta 1, previews and stable releases share one signing "
        "identity, so newer versions can update the app without uninstalling it. "
        "Alpha 6 and alpha 7 used different keys and cannot update to this identity. "
        "Android OAuth requires separate registrations tied to the APK signing "
        "identity; desktop keys alone do not enable it.\n"
    )
    if macos not in MACOS_SIGNING:
        raise ValueError(f"Unknown macOS signing: {macos}")
    signing = (
        "Windows downloads are unsigned, so Windows security prompts are expected. "
        "macOS downloads are signed with a Developer ID and notarized by Apple. "
        if macos == "developer-id" else
        "Windows downloads are unsigned. macOS downloads are ad-hoc signed, "
        "not Developer ID signed or notarized; OS security prompts are expected. "
    )
    return (
        "Desktop builds for Linux and Windows on x64 and arm64, and macOS Apple "
        "silicon and Intel. Linux testers can choose AppImage, Debian, RPM, or "
        "Flatpak on either architecture.\n\n"
        "The Debian packages need Debian 12 or later, or Ubuntu 22.04 or later. "
        f"Install one with `sudo apt install ./flectar-mail-{version}-linux-x64.deb` "
        "(or `-linux-arm64.deb`).\n\n"
        "The RPMs support Fedora 43 and 44, openSUSE Tumbleweed and Leap 16.0, and "
        "Red Hat Enterprise Linux 10 and its rebuilds, on x86_64 and aarch64. Each "
        "package is built on Fedora 43 and tested in clean containers on all of "
        "them, including PDF rendering and startup. They are signed, and the "
        "repository at https://flectar.github.io/mail/rpm/ serves the same files "
        "and keeps them updated; docs/install.md has the commands. To install a "
        f"download directly, use `sudo dnf install ./flectar-mail-{version}-linux-x64.rpm` "
        "(or `-linux-arm64.rpm`), or `sudo zypper install` on openSUSE; if a graphical "
        "installer reports a conflict, this command shows the dependency details.\n\n"
        "Gmail and Outlook sign-in require a bundled OAuth registration or your own "
        "keys in **Sign-in settings** on the welcome screen. IMAP/SMTP and JMAP "
        "do not require Google or Microsoft app keys. Provider policies still apply.\n\n"
        + signing +
        "macOS requires version 14 or later. Updates are installed manually.\n\n"
        "Download the installer for your platform, or use a ZIP for manual "
        "installation. The preview Flatpak is a sideloaded bundle and does not "
        "receive Flathub updates yet; close-to-tray is disabled in that package. "
        "SHA256SUMS covers every download, and GitHub "
        "records signed build-provenance attestations.\n\n"
        "The iOS app (iOS 17 or later) is unsigned. Sideload it with AltStore, "
        "SideStore, or Sideloadly, which sign it with your Apple ID; see "
        "https://github.com/flectar/mail/blob/main/docs/install.md#ios. In AltStore "
        "or SideStore, add the source "
        f"{ios_release.source_address('flectar/mail')} to receive updates.\n\n"
        + android
    )


if __name__ == "__main__":
    version = os.environ["RELEASE_VERSION"]
    published = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    macos = prepare(Path("release-assets"), Path("dist"), version, os.environ["GITHUB_REPOSITORY"], published)
    Path("release-notes.md").write_text(release_notes(version, macos), encoding="utf-8")
