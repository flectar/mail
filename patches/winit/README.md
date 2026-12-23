# winit patches

## The accent menu of a held key on macOS

On macOS, holding a letter key opens a menu of its accented letters, such as ü
for u. In Flectar Mail the menu never opened: holding u typed uuuu, and ü could
only be typed with a dead key such as Option-U.

AppKit opens the menu only for a text view that reports where its cursor is.
winit 0.30's view always answers `selectedRange` with `{NSNotFound, 0}`, so
AppKit kept the menu closed and sent each repeat as another u. When the menu
is open, AppKit keeps the held key's repeats and the keys that work the menu
without calling the view back, and gives the picked letter to
`insertText:replacementRange:` with the range of the u before the cursor,
outside any key event when it is clicked. winit sent those keys to the
application anyway and dropped such text.

Upstream:

- [winit#4748](https://github.com/rust-windowing/winit/pull/4748) (main)
  reports the cursor and delivers text sent outside a key event, which fixes
  the emoji picker and Dictation. The menu then opens, but picking ü types uü,
  since winit doesn't know the text before the cursor.
  [winit#4749](https://github.com/rust-windowing/winit/pull/4749) backports it
  to 0.30.
- [winit#4785](https://github.com/rust-windowing/winit/pull/4785) (main)
  answers `selectedRange` and `attributedSubstringForProposedRange` from the
  text the application gives as surrounding text, and reports the replacement
  ranges of `insertText` and `setMarkedText` as `Ime::DeleteSurrounding`.
- [winit#4903](https://github.com/rust-windowing/winit/pull/4903), stacked on
  #4748 and #4785, keeps the menu's keys from the application.

## Compose tables on Linux

winit loads the locale's Compose file for dead keys and the Compose key before
the first window is made. On X11 without an input method server, libX11 parses
the file when winit opens the input method, and xkbcommon parses it again on
X11 and Wayland alike. With the `en_US.UTF-8` file that took 20 ms and 5 ms of
the 47 ms until Flectar Mail's window was shown, and the tables kept 0.4 MiB
of private memory (22 December 2026, Debian 13). Nothing needs them until a key
is pressed. Qt's compose support loads its table with the first key press too
(`QComposeInputContext::ensureInitialized`), and GTK 4 loads its own on another
thread.

## Sources and adaptation

`crates/winit` is the published 0.30.13 archive, revision
`e9809ef54b18499bb4f2cac945719ecc2a61061b`, plus four patches.

`0001-dependency-scanner.patch` lists four dependencies that `cargo machete`
can't see used: `cfg_aliases`, which only the build script imports, and `ndk`,
`wayland-backend` and `wayland-protocols`, which this release doesn't import.

`0002-macos-emoji-picker-and-dictation.patch` is winit#4749 unchanged.

`0003-macos-accent-menu-of-a-held-key.patch` brings winit#4785 and the key
handling of winit#4903 to 0.30:

- `WindowExtMacOS::set_ime_surrounding_text` takes the text around the cursor,
  without preedit, with the cursor and selection as byte offsets.
  `selectedRange`, `markedRange` and `attributedSubstringForProposedRange`
  answer from it, with the marked text at the cursor.
- The replacement ranges of `insertText` and `setMarkedText` go out as the new
  `Ime::DeleteSurrounding`, winit 0.31's event, right before the commit or
  preedit. A range apart from the selection is skipped, since it would also
  delete the text in between. Text given with a replacement range, or outside a key event, is
  committed, and the key that picked it is not sent.
- A held key's repeats and, while the accent menu is open, the keys that work
  it are not sent to the application when `interpretKeyEvents` calls nothing
  back. The menu counts as open once AppKit asks for the cursor during the
  hold. Keys pressed with Cmd are always sent, since AppKit calls nothing back
  for Cmd shortcuts either.

Slint's winit backend gives the text and handles `Ime::DeleteSurrounding`
(`patches/slint-winit/0012-macos-surrounding-text-for-the-input-method.patch`).

`0004-linux-load-compose-tables-when-text-needs-them.patch` opens the X11 input
method when a window first allows IME, which Slint does when a text input gets
the focus. winit already gives keys to the input method only in such a window,
and until then it works as it does where no input method can be opened. An input
method server that starts after the application, as at login, is also found
then. xkbcommon's table is loaded with the first key event.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched crate.

## Verification and removal

```sh
python3 scripts/verify-winit.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate and
that their lockfiles resolve it locally.

Patches 0002 and 0003 go together with Slint winit patch 0012 when a winit
release that Slint uses has winit#4748, winit#4785 and winit#4903, and Slint
gives winit the surrounding text. Patch 0004 stays until winit loads compose
tables on demand. When none is left, remove the vendored crate, this directory,
the three manifest patches, the root workspace exclusion, the `.gitignore` and
`.gitattributes` entries, the verifier, its CI step and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`.
