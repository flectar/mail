# The vendored winit

The vendored winit differs from the published one in thirteen things. On macOS
these are the accent menu of a held key, the text an input method gives without
marking it first, where the window buttons sit, what
the application learns when a window leaves full screen and what becomes of a
word an input method hasn't finished, on Windows that word too and how winit
learns whether apps are light or dark, on Linux when it loads the compose
tables, and on X11 when it tells an input method where the cursor is, which
preedits it passes on, how often it counts a step of the wheel and what composes
accents without an input method. Under
Wayland it also tells when a scroll event happened, and that a swipe starts
when the wheel was used before it.

## The accent menu of a held key

Holding a letter key opens a menu of its accented letters, such as ü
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

Upstream has these changes for it:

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

## Text an input method doesn't mark first

An input method can insert text at a key press without marking it first. winit
dropped such text and sent the key's own letter, so a Chinese input method that
inserts `，` or `“` typed `,` and `"`
([winit#4576](https://github.com/rust-windowing/winit/pull/4576)).

Apple's Korean input method inserts the first letter this way, asks where the
cursor is, and later replaces the letter with the syllable, or marks it if the
answers don't fit. It got the place from before the letter, so 한글 came out as
ㅎㅏㄴ글 ([winit#4759](https://github.com/rust-windowing/winit/pull/4759)), and
a full stop after a syllable got lost.

## The window buttons

The integrated window frame has the application's own toolbars at the top of
the window, with AppKit's window buttons over them, in the middle of the top
row as in Finder and Mail. An application can't move the buttons there itself:
AppKit puts them back whenever it lays the title bar out, and the ×, − and +
they show under the pointer stay where they were. AppKit centres them in the
title bar, though, and an empty toolbar in the unified style makes that as
high as the row, 52pt.

[winit#3960](https://github.com/rust-windowing/winit/pull/3960) (main) adds
that to winit as `with_unified_titlebar` and `set_unified_titlebar`.

## A window that left full screen

After full screen, Flectar Mail opened maximized the next time. AppKit gives a
window its old size about half a second before it says that the window left full
screen. An application can only read the window's state when it resizes
([winit#2334](https://github.com/rust-windowing/winit/issues/2334)), and at
that last resize `fullscreen` still answers that the window is in full screen.
Slint therefore took it to be so until the next resize.

## A word the input method hasn't finished

Going to another text field ends a word that is being composed, in Japanese or
Korean for example, and the text keeps what stands there
(`patches/slint-core/README.md`, 0018). winit only forgot its own copy of the
marked text, though. The input method went on with the word at the next key, in
the other field
([winit#4745](https://github.com/rust-windowing/winit/pull/4745)).

On Windows winit only takes the input method's context away from the window.
That can make the input method give the word as its result, and winit passed
such a result on, so the word could come once more, in the other field. Qt, SDL
and Firefox cancel the composition first, with
[`ImmNotifyIME`](https://learn.microsoft.com/en-us/windows/win32/api/imm/nf-imm-immnotifyime)
(`QWindowsInputContext::reset`, `IME_ClearComposition` and
`IMMHandler::CancelComposition`).

## The apps' mode on Windows

With the app's theme on System, a change of the default app mode in Windows
could leave the app in the mode before
([winit#4161](https://github.com/rust-windowing/winit/issues/4161)). Windows
announces the change with `WM_SETTINGCHANGE`, and winit asks uxtheme's
undocumented `ShouldAppsUseDarkMode` while it handles that message. uxtheme
still gives the old answer then, on Windows 11 24H2 and 25H2, and the new one
only from the next such message on. The registry has the new mode at once.

[winit#4453](https://github.com/rust-windowing/winit/pull/4453) (main) reads
the registry and asks uxtheme only where the value is missing.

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

## The cursor's place and an input method's answer on X11

With IBus on X11, the space that ends a Korean word landed before the word's
last syllable, and so did Return and a full stop. For such a key IBus empties
the preedit, commits the syllable and gives the key back. The emptied preedit
moves the cursor, and winit told the input method so at once, with
`XSetICValues`, which waits for the reply. The commit and the key arrive during
that wait, and libX11 puts each back at the front of its queue
(`_XimCommitRecv` and `_XimForwardEventRecv` in `imDefLkup.c`), so the key came
out first. libX11 sends the place for this kind of preedit since 1.8.2.
[winit#4777](https://github.com/rust-windowing/winit/issues/4777) has the same
cause. There a Vietnamese engine of fcitx5 corrects a word with Backspace keys
of its own, and they get mixed up with the text.

winit now keeps the latest place until no event is queued and nothing has come
from the input method for 150 ms. Someone who types without a pause never
leaves that much, and the window with the candidates would fall behind. So the
place also goes out right before the next key press or release, if the input
method was quiet for 30 ms. That key is put back into the queue first.
Otherwise a late answer to an older key would land behind it, and libX11 could
put the new key into the text ahead of the older ones. The measured answer
times are beside the two constants in
`src/platform_impl/linux/x11/ime/spots.rs`.

## The preedit after a commit on X11

With fcitx5 on X11, only the first syllable of a Korean word showed while it was
typed, and a click into another field lost the last one. An input method can
commit text and draw the next preedit without ending and starting it again.
winit took every commit for the end and dropped such a preedit, so the
application never knew of it and couldn't keep it.

[winit#4887](https://github.com/rust-windowing/winit/pull/4887) lets a preedit
with text start the composition again, and an empty one end it.

## Raw mouse and keyboard reports on X11

winit asks for raw reports of the mouse and the keyboard while one of its windows
has the focus. On X11 it also asked for them at the start, before any window
had it. An application that started without a window was woken by every move of
the mouse and every key in other applications. A window that closes while it has
the focus still leaves the reports on, which only the application can prevent by
never asking for them, as Slint's backend does since its patch 0034.

## Sources and adaptation

`crates/winit` is the published 0.30.13 archive, revision
`e9809ef54b18499bb4f2cac945719ecc2a61061b`, plus sixteen patches.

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

For patch 0003, Slint's winit backend gives the text and handles `Ime::DeleteSurrounding`
(`patches/slint-winit/0012-macos-surrounding-text-for-the-input-method.patch`).

`0004-linux-load-compose-tables-when-text-needs-them.patch` opens the X11 input
method when a window first allows IME, which Slint does when a text input gets
the focus. winit already gives keys to the input method only in such a window,
and until then it works as it does where no input method can be opened. An input
method server that starts after the application, as at login, is also found
then. xkbcommon's table is loaded with the first key event.

`0005-macos-unified-titlebar.patch` brings winit#3960 to 0.30, with two
additions:

- The toolbar shows icons only. By default it keeps room for a label under
  each item, which makes the title bar 66pt high.
- In full screen the toolbar hides and shows with the menu bar, through
  `NSApplicationPresentationAutoHideToolbar`. Without it the empty bar stays
  over the top of the content.

`0006-windows-the-apps-mode-from-the-registry.patch` is winit#4453 for 0.30.

`0007-macos-resize-after-full-screen.patch` sends one more `Resized` once the
window has left full screen, or couldn't enter it. Upstream has no change for
this yet.

`0008-macos-discard-marked-text.patch` is winit#4745 for 0.30.

`0009-windows-cancel-the-composition.patch` cancels the composition before the
window loses its input context, and ignores what still comes of it. Upstream
has no change for this yet.

`0010-x11-set-the-cursor-s-place-when-the-input-method-is-quiet.patch` holds the
place back in `ImeSpots`. The event loop wakes up once to send it. Only
`ImeSpots` can make the `QuietSpot` that `Ime::send_xim_spot` takes, so code that
sends a place at once doesn't compile. Upstream has no change for this yet.

`0011-x11-keep-the-preedit-after-a-commit.patch` is winit#4887 for 0.30. It
needs patch 0010, because more preedits reach the application with it, and so
more places reach the input method in the middle of an answer.

`0012-x11-count-a-step-of-the-wheel-once.patch` is
[winit commit 03dad26c](https://github.com/rust-windowing/winit/commit/03dad26c43f91cf4c985fb0a7dafa8f3ef48b746)
for 0.30. A wheel that arrives as presses of a mouse button, as from tools that
send input, scrolled at the press and again at the release.

`0013-macos-text-that-was-not-marked-first.patch` holds text inserted during a
key press until AppKit is done with the key. If it is the key's own text and
nothing else came of the key, the key carries it as before, so shortcuts and key
handlers see the same keys. Anything else is committed and the key isn't sent.
Qt tells the two apart the same way (`QNSView`'s `insertText:replacementRange:`).
The held text already counts in the answers about the text and the cursor.
Those are worked out in `src/platform_impl/macos/surrounding_text.rs`, for the
whole text now, and `tests/surrounding_text.rs` covers them.
`characterIndexForPoint` answers `NSNotFound` instead of the first letter.
Upstream has open pull requests for parts of this, and no change yet.

`0014-macos-keys-the-input-context-keeps.patch` doesn't send a key that types
text, or that has none yet, when AppKit calls nothing back for it, unless it is
pressed with Cmd or Control. With Unicode Hex Input, Option and 0 0 E 9 typed
00eé instead of é. On six Latin and Cyrillic layouts no other key with text
stays without a call (macOS 26). Upstream has no change for this yet.

`0015-macos-send-the-key-that-ends-a-syllable.patch` sends the key after the
committed text when a command came with it, as Return after a Korean syllable
does. A Return that only confirms a word in Chinese or Japanese brings no
command, so it still adds no line. A key that types text itself, as one bound to
a text and a command, isn't sent after its text was committed. Upstream
has no change for this yet.

`0016-macos-end-a-syllable-with-its-text-field.patch` tells the input method
when a text input is gone, or a mouse button is pressed, also when no text is
marked. Apple's Korean method marks none as it composes, and on the next change
of the keyboard it put its last syllable in once more, into the text input that
had the focus by then or at the place of the click. AppKit gives each of its
text views an input context of its own, and ends a composition at a click. Qt
tells the input method at every change of the text input as well
(`QCocoaInputContext::setFocusObject`). Upstream has no change for this yet, and
winit#4905 reports the click.

`0017-wayland-when-a-scroll-event-happened.patch` passes on the time that Wayland
gives with a scroll event of a touchpad. Slint's glide after a swipe starts at
the speed of the fingers, and takes it from these times (slint-winit's patch 0033
and slint-core's patch 0032). The events of a wheel get none. Upstream has
[winit#4696](https://github.com/rust-windowing/winit/pull/4696), merged on 16
December 2026 for 0.31, which gives every such event an `event_time` and also
handles the wrap of Wayland's 32 bits.

`0018-wayland-start-a-swipe-after-the-wheel.patch` keeps the wheel out of the
phase of a swipe, also the parts of a step that compositors built on smithay send
in pixels. The first swipe on a touchpad after the wheel had no
start, so Slint took it for steps of the wheel and the content didn't glide on.

`0020-windows-ask-once-for-the-scancodes.patch` asks Windows once for the
scancode of each of the 256 virtual keys when it reads a keyboard layout. winit
asked again for each of the 16 combinations of modifiers, which don't change
it. The 16 tables of keys are made for the keys the layout has instead of for
256 each. Their contents and the time at which a layout is read stay the same.

`0021-x11-compose-with-xkbcommon-alone.patch` opens only the input method that
`XMODIFIERS` names. Without one, winit had Xlib compose the accents, which reads
the locale's whole Compose file at the first text input, 6 to 8 ms on the
window's thread and 0.4 MB, though xkbcommon has a table of the same file. Now
xkbcommon composes them there, as it does under Wayland and outside a text. In a
text it goes by each press of a held key, and a key that breaks a sequence isn't
sent, as with Xlib, so Backspace after an accent only takes the accent back. A
server that doesn't run yet, or that ends, is waited for. The window keeps
what it asked for meanwhile, and a word that such a server had begun is ended.

`0019-x11-no-raw-reports-before-a-window-has-the-focus.patch` starts without these
reports. The first window that gets the focus asks for them, as before, if the
application wants them. Upstream knows of it
([winit#4755](https://github.com/rust-windowing/winit/issues/4755)) and has no
change yet.

`0023-x11-a-window-s-background.patch` lets the application say what the X server
fills a window with before anything is drawn into it. Without that, a window that
is shown before its first picture has what was on the screen before.

`0024-x11-connect-early.patch` lets the application open the connection to the X
server that the event loop takes later, while it waits for something else.

`0025-x11-open-maximized.patch` lets a window that is made hidden and maximized
show as that on X11. winit asked the window manager before the window was there,
and it left that alone. The window now has the state as a property, which the
window manager reads as it shows it, and winit asks once more right after for one
that doesn't. The window tells the size it probably gets, the part of its monitor
that no panel covers, and keeps its own as the one it is restored to.

`0026-windows-show-maximized.patch` lets the application show a hidden window
maximized in one step on Windows. winit showed it at the size it is restored to
first.

`0027-when-a-press-was-made.patch` passes on when the system says that a button or
a finger went down or up, in milliseconds. X11 and Wayland send that time with the
event, Windows has it with the message (`GetMessageTime`), and AppKit and UIKit
have a `timestamp`. winit gives none on Android, on Orbital and in a browser.

`0022-x11-keep-whether-a-window-is-minimized.patch` keeps the answer to whether a
window is minimized until the window manager changes the window's state. winit
asked the X server each time and waited for its answer, and Slint asks for every
frame of an animation. The event that tells of a window that is back can come
before the one that tells of its new state, so the window is drawn again when the
answer changes.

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

The unit tests of patch 0010 cover when a place may go out, but not the order in
which libX11 hands out the events, which takes a real input method. After a
change to it, or to winit or libX11, type in the message of a new email on X11:

- with IBus and Hangul, `dkssud` and a space, `dkssud` and Return, `gks` and a
  full stop. It has to read 안녕, a space, 안녕, a new line and 한 with the full
  stop after it.
- with a Chinese or Japanese engine, fast and without a pause over the end of a
  line. The window with the candidates has to follow to the new line.
- with either, while the input method is paused with `kill -STOP` for more than a
  second and then goes on with `kill -CONT`. The letters have to keep their order.

After a change to patch 0021, type on X11 without an input method, with a
Spanish layout and a Compose key: an accent with a, twice, with q, with Backspace
and with Return, and a Compose sequence. Then start fcitx5 after the app, end it
in the middle of a word and type on.

Patches 0002 and 0003 go together with Slint winit patches 0012 and 0028 when a
winit release that Slint uses has winit#4748, winit#4785 and winit#4903, and
Slint gives winit the surrounding text, on a Mac all of it. Patch 0004 stays
until winit loads compose tables on demand. Patch 0005 can go once such a
release has winit#3960 and both additions, or once `src/window_chrome/macos.rs`
makes them itself on the window's toolbar and delegate. Patches 0006, 0008, 0011
and 0012 can go once such a release has winit#4453, winit#4745, winit#4887 and
winit commit 03dad26c, patch 0017 with winit 0.31, patch 0018 once winit starts
such a swipe itself, patch 0020 once winit asks only once, patch 0007 once
winit announces a window's new state after the change, as winit#2334 asks,
patch 0009
once winit ends a composition itself when an input method is no longer allowed,
patch 0019 once winit#4755 is fixed,
and patch 0010 once winit#4777 is fixed, or once the oldest libX11 that Flectar
Mail runs on has
[libX11!313](https://gitlab.freedesktop.org/xorg/lib/libx11/-/merge_requests/313).

Patch 0013 stays until such a release commits text that wasn't marked first and
counts it at once. After a change to it, type on a Mac with Apple's Korean input
method, right after switching to it, 한글 and a full stop, and with Pinyin a
comma and quotation marks, in the subject and in a long message. For patch
0016 type 한글, click in front of it, change to another keyboard and back, and
type 하나. It has to read 하나한글.

Patch 0014 stays until winit leaves out the keys AppKit keeps, patch 0015 until
it sends a key whose command follows a commit, and patch 0016 until it ends a
composition without marked text as well.

Patch 0022 stays until winit keeps this answer itself. Patch 0023 goes with patch
0060 of `patches/slint-winit`, and patch 0024 only saves time. Patch 0025 stays
until winit makes a window maximized before it shows it; its size goes with patch
0062 of `patches/slint-winit`. Patch 0026 goes with patch 0063 there,
and patch 0027 with the core's 0076.

When none is left, remove the vendored crate, this directory, the three
manifest patches, the root workspace exclusion, the `.gitignore` and
`.gitattributes` entries, the verifier, its CI step and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`.
