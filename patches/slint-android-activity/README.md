# Android backend patches

Since Slint 1.18 the Android backend sends Back as a `Key.Back` key and
finishes the activity when no element takes it. Flectar Mail steps back through
its screens from the window's close request, which is how Back reached it
before, and a key needs an element with focus, which a phone often lacks after
a tap.

Slint 1.19 places the selection handles and the text menu only from input
method updates, which read-only text never sends. A long press on a focused
read-only `TextInput` selected a word without handles, and its menu opened in
the top left corner of the screen without Copy.

Android's back gesture begins as a touch at the edge of the screen, which
Android cancels once it takes the swipe for Back. Slint passed the touch on at
once, and its press outside an open menu or list closed it, as a tap outside
does, so the Back that followed found nothing open and stepped back past it.

Android reports the button of a mouse as a touch that has the button in its
state, and as an event of the button too. Slint passes both on, so one click
presses twice, once as a finger and once as the mouse. In text that can make a
double click, which selects the word, and a right click can tap what is under
it as well.

An Android keyboard can keep a word open for corrections. Slint 1.19.1
removes that word from the editable text and displays it at the cursor.
A period can then land before the word, and Backspace can delete the
preceding space or do nothing. A late keyboard update can undo a key.

The keyboard also marks the word a click puts the cursor in, a moment later.
Slint took the cursor that came back with the mark as well, which undid a
double click that had selected the word by then.

Turning a device takes the focus from the window for a moment. Slint then told
Android that there is no text to edit and hid the keyboard, which didn't always
come back.

Before the keyboard moves, Android reports where it will be in the end. Slint
passed that on at once, and what stands above the keyboard could jump to its
last place for a frame, go back and only then move along.

Slint's view always calls itself a text editor. After a key press, on a hardware
keyboard for example, Android gives a view of a new window the focus without a
touch, and Android 8 always does. It could then open the keyboard over the mail
list as the app started.

Slint runs the timers that are due before it takes the touches that have come
in. After a slow frame a finger that had long moved on still counted as resting.
The long press then selected the word at the old cursor while a message
scrolled.

The round handles under the cursor and at the ends of a selection stayed on the
screen once their line had scrolled away. The cursor's showed in an empty field
too, came back with every swipe over the text, stayed until the next letter and
did nothing when it was tapped.

A word that is held in Android's own text fields is selected while the finger
still rests, and that can be felt. In a field without the focus Slint selected
it only as the finger lifted, and nothing was felt in any field.

A finger on a handle covers the letters it goes past. Android's own text fields
show them above it, which Slint doesn't.

In a search the Return key of the keyboard was the same as in any other text
input. A keyboard can send a sign to an input for numbers. Slint then refused
the digits as well, as they came together.

Slint tells the core when a finger did something, but not when a mouse did. It
counts how long a finger is held from when the application gets to it, which a
busy one does late.

The menu at a text copies and pastes its letters alone, also where the
application keeps their formatting. Copying more than about 1 MB of text ended
the application, as Android passes no more than that.

The cursor goes on blinking while the magnifier shows it.

The menu at a held word waits until the finger lifts, and the finger feels the
hold, once the view's own timer for that has run. An application that draws the
text itself selects the word with a timer of its own, which can be first.

## Sources and adaptation

`crates/i-slint-backend-android-activity` is the published 1.19.1 archive,
revision `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus the patches below.
`0004`, `0005` and `0011` are adapted backports, the others are ours.
`0001-back-as-close-request.patch` sends a Back that no element takes to the app
as a close request, whether it comes as `KEYCODE_BACK` or through
`OnBackInvokedCallback`, and the activity finishes only when the app lets the
window close.

Android 16 turns `OnBackInvokedCallback` on for apps that target it. It then
gives a Back key to the callback when it's released, and hands both halves of
the key on to the backend as well, the release marked as cancelled.
android-activity doesn't expose key flags, so the backend can't tell that
release from a real one, and one press went back twice. With the keyboard up,
the keyboard's callback hid it and the cancelled release then closed the app.
The activity in `AndroidManifest.xml` turns the callback off with
`android:enableOnBackInvokedCallback="false"`, as
[Slint #15380](https://github.com/slint-ui/slint/issues/15380) suggests, so
Back comes once, as a key, on every version, and the keyboard takes it first
while it's up.

`0002-read-only-text-menu.patch` handles the updates that the core's
`0006-read-only-selection-updates.patch` sends for read-only text. It gives
them the input type `TYPE_NULL`, so the menu offers Copy and Select all but no
Cut or Paste. It shows handles only for a selection and takes their color from
the focused text. While nothing is selected it passes on only the first update,
because a scrolled text sends one on every move.

Slint 1.19.0 stopped with `todo!()` when Android reported a pointer scroll,
which a mouse wheel or a touchpad sends
([Slint #14494](https://github.com/slint-ui/slint/issues/14494)). Slint 1.19.1
turns it into a scroll event, so the backport of
[Slint #14495](https://github.com/slint-ui/slint/pull/14495) that this
directory carried for 1.19.0 is gone.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the Android lockfile resolves the patched crate. Only the Android
app links this backend, so only `platform/android/Cargo.toml` patches it.

`0003-held-touch-outside-popup.patch` holds back a touch that goes down
outside the open popup, where its press would close the popup, until it ends.
Lifted, it comes as the tap it was and closes the popup then, if the popup is
still open. Cancelled, as the back gesture's touch is, it never comes, and the
Back that follows closes the popup. A second finger lets it through at once.

`0004-android-composition.patch` backports
[Slint #14216](https://github.com/slint-ui/slint/pull/14216)
([14feba7](https://github.com/slint-ui/slint/commit/14feba71abe3c5bea8c143a9e84f95ca12876c1c)).
Android's [InputConnection](https://developer.android.com/reference/android/view/inputmethod/InputConnection)
tracks composition and selection independently. The whole word stays in
the field, and each change to it fires `edited`. The Java editable keeps
the composing range. Read-only selections still reach the text menu
immediately, without opening an input connection. The Rust code that applies
an edit lives in `ime.rs` so the field tests can run it on the host.

`0005-input-method-key-order.patch` backports
[Slint #15426](https://github.com/slint-ui/slint/pull/15426)
([e9ac8c6](https://github.com/slint-ui/slint/commit/e9ac8c65a61629e162a7cad661bf783933ec830b)).
The connection sends pending text before a key, even inside a batch.
Both go through Slint's event loop. Selection updates to the keyboard
wait until the outermost batch ends. System keys such as Back keep
Android's usual dispatch. A closed connection cannot edit the field,
even if the keyboard restarted in the same field. An open one can, even
if it isn't the newest. After it has bound a keyboard, Android asks for a
connection that it
[drops](https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-14.0.0_r1/core/java/android/view/inputmethod/InputMethodManager.java#2705).

The keyboard may also move the cursor *after* sending the key. For that
order, the composition backport tells Rust whether Android actually changed
the text. If only the selection changed and the field already has newer
text, the old copy cannot overwrite the key.

`0006-keep-the-input-of-a-window-without-the-focus.patch` leaves the input
connection and the keyboard alone when the window loses the focus, and hides
only the handles and the text menu. Android remembers whether the keyboard was
open for a window that gets the focus back with an editor in it
([`InputMethodManagerService`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/inputmethod/InputMethodManagerService.java)),
and hides it for one without
([`ImeVisibilityStateComputer`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/inputmethod/ImeVisibilityStateComputer.java)),
at times after the app had asked to show it again. When the focus is back, the
backend asks for the keyboard only if it was open before, so one that Back put
away stays away. Android 11 can take the keyboard from the window just before the
focus, so one that went within the last second counts as open. The backend also
hid the keyboard for every new surface, and an app that comes back from the home
screen gets one. That undid what Android had just given back, so it now does this
only at the start and for a keyboard that was put away. A field that went away
meanwhile gives up its connection when the focus is back.

`0007-run-change-handlers-before-waiting.patch` runs the handlers of changed
properties before the event loop waits, as `patches/slint-winit` does on the
desktop. Back over an open question asks the question to close in such a
handler, and nothing else happens then, so it closed only at the next touch.

`0008-mouse-is-no-finger.patch` takes a touch with a mouse button in its state
as the mouse's, with its moves and its release. Android sets
[these buttons](https://developer.android.com/reference/android/view/MotionEvent#BUTTON_PRIMARY)
only when the user pushes one, never for a finger or the tip of a stylus. The
first event that has the button counts, as touchpads send no event of the
button
[before Android 14](https://android.googlesource.com/platform/frameworks/native/+/refs/tags/android-13.0.0_r1/services/inputflinger/reader/mapper/TouchInputMapper.cpp).
Two fingers that scroll on a touchpad press no button and stay a touch.

`0009-marked-word-selection.patch` keeps the marked word, Android's composing
region, on the Java side. As in Android's own text fields, only the keyboard
moves the mark while the text stays the same. Slint no longer hears of a mark
that moves alone, and a selection made in Slint no longer brings an older mark
back, whose word the next letter would have replaced.

`0010-wait-for-the-keyboards-movement.patch` holds back the insets that come
while the keyboard moves. The ones between `onPrepare` and the first step are
those of the movement's end
([`WindowInsetsAnimation.Callback`](https://developer.android.com/reference/android/view/WindowInsetsAnimation.Callback)).
A view draws only after that step, but Slint draws on a thread of its own. The
listener is adapted from Compose's, which waits in the same way
([`WindowInsets.android.kt`](https://github.com/androidx/androidx/blob/androidx-main/compose/foundation/foundation-layout/src/androidMain/kotlin/androidx/compose/foundation/layout/WindowInsets.android.kt)).
Android 11 doesn't tell of an animation that is cancelled before it starts, so
there the insets go on right after the layout if none has started by then. After
the movement the last ones go on, but only once a layout that Android has asked
for is done. On Android 16 a swipe for Back over the keyboard closes it for the
layout as it begins. When the swipe is given up, the insets of the open keyboard
come with that layout
([`ImeBackAnimationController`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android16-release/core/java/android/view/ImeBackAnimationController.java)).
Before Android 15 Android lays the views out between the system bars and doesn't
tell them of the movement
([`ViewGroup`](https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-14.0.0_r1/core/java/android/view/ViewGroup.java#7440)),
so nothing changes there.

`0011-keep-the-view-out-of-the-focus-order.patch` backports
[Slint #15217](https://github.com/slint-ui/slint/pull/15217)
([833770f](https://github.com/slint-ui/slint/commit/833770f748103625ae0eb778ad4510e572cc02cb)).
The view can take the focus only while a text input wants the keyboard. The rest
is ours, and `0006` needs it to keep a keyboard away that was put away. Android
can open the keyboard for a text editor that still has the focus as the window
comes back from the launcher, so the view gives the focus up when the window
goes. With the window's focus the view takes it back alone, as the input method
of a hardware keyboard needs that connection to write Korean, Japanese or
Chinese. Of several quick changes of the window's focus, which a turn can bring,
Android tells only the last, so a loss that it left out is made up for. Before
Android 11 a keyboard is known only by what it leaves of the window, and the
system's bars alone no longer count as one.

`0012-touches-before-timers.patch` takes the touches that wait before the timers
that are due, as Android's own
[`MessageQueue`](https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-14.0.0_r1/core/java/android/os/MessageQueue.java#335)
does. The change handlers run in between, since those stop the timers that the
touches have ended. A long press waits until the text says that it was pressed
(the core's `0026-tell-when-a-text-is-pressed.patch`), as the word it selects is
the one at the cursor. Slint went by the place of the text input, which says
little where an app draws the text itself and keeps a transparent input at the
cursor. A finger that rests beside a field someone types in selects nothing. One
that moves 8 px ends the press, for from there on it scrolls.

`0013-handles-as-in-android.patch` lets the handles come and go as in Android's
own
[`Editor`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/Editor.java).
The cursor's comes with a tap on the text, and in an empty field with the menu
of a long press. It goes with the next letter or four seconds after the last
touch, and a tap on it that leaves the cursor in place opens the menu. A handle
shows while the bottom of its line does, from which it hangs. Slint looked at
the top. One that a finger holds stays until the finger lifts, since the drag
would end with the handle's window. The menu of a selection stays away while a
finger drags one of its handles. In a pop-up, dragging a handle now moves the
cursor to the finger. A field that was held without the focus selects the word
as the finger lifts, which is when it gets the focus.

`0014-handles-at-the-text-that-shows.patch` takes the letter under a dragged
handle from the text that shows. An application can draw that itself, and then
says which letter is where (the core's
`0030-a-text-the-application-draws.patch`).

`0015-handles-beside-right-to-left-text.patch` hangs the handles of a selection
outside it in Arabic and Hebrew too, as Android's own do. Such letters start on
the right, and both handles hung under the word that was marked, one over the
other where it is short. As in Android, a handle goes by the letter at its end
of the selection and doesn't turn under a finger.

`0016-a-held-word-without-the-focus.patch` goes by the text input that is
pressed when none with the focus is. The input still gets the focus and the
keyboard as the finger lifts, as in Android, where the handles and the menu show
as well. It needs the core's `0035-what-a-finger-holds.patch`.

`0017-magnify-the-letters-at-a-handle.patch` shows the letters at a dragged
handle in Android's own
[Magnifier](https://developer.android.com/reference/android/widget/Magnifier),
which there is since Android 9. As in Android's text fields it follows the
finger along the middle of the line, stops at the line's ends and leaves out
letters that are too large for it. A long press that opens the text menu can be
felt, and so can each letter a handle goes past on the few phones whose own text
fields do that (`config_enableHapticTextHandle`).

`0018-search-key-and-numbers.patch` asks the keyboard for its Search key
([`IME_ACTION_SEARCH`](https://developer.android.com/reference/android/view/inputmethod/EditorInfo#IME_ACTION_SEARCH))
in a text input for searches. It arrives as Return, as before. In one for
numbers it leaves out what isn't a digit and has the keyboard go on from there,
as Android's own fields do
([`NumberKeyListener`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/text/method/NumberKeyListener.java)).

`0019-when-a-mouse-clicked.patch` tells that too, for the core's
`0037-when-a-press-was-made.patch`, and counts a long press from when the finger
came down.

`0020-copy-and-paste-with-formatting.patch` leaves Cut, Copy and Paste to an
application that keeps the formatting of what is pasted (the core's
`0042-text-input-on-ios.patch`), by pressing its keys for them. The menu then
also has Android's own Paste as plain text, whenever the clipboard has
formatting, as in Android's text fields
([`TextView`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/TextView.java)).
Text that is too large to copy only leaves the clipboard as it was, as there.

`0021-the-cursor-in-the-magnifier.patch` keeps it in sight there, as in
Android's own text fields
([`Editor`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/Editor.java)),
by the core's `0043-the-cursor-in-a-magnifier.patch`. Slint 1.20 has a magnifier
of its own from Android 10 on, which does so too
([Slint #14827](https://github.com/slint-ui/slint/pull/14827)).

`0022-a-held-finger-on-drawn-text.patch` does both when such an application says
that it has selected the word, by the core's
`0044-a-held-finger-on-drawn-text.patch`.

## Verification and removal

```sh
python3 scripts/verify-slint-android-activity.py
cargo test --locked --workspace --test search_fields --test composer_opening_focus
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks the Android manifest patch and that the Android lockfile resolves the
local crate for Slint 1.19.1.

The [Android tests](../../platform/android/TESTING.md#keyboard-input) exercise
the Java connection. Drop `0004` and `0005` when a Slint release includes
both upstream fixes and handles both orders of the key and the end of
composition, and `0011` without our own steps when one includes its fix. Recheck
read-only selection with `0002` and update the host tests and the test APK's
Java source path when replacing the backend.

Drop `0002-read-only-text-menu.patch` together with the core's
`0006-read-only-selection-updates.patch` when a Slint release places the text
menu of read-only text. Drop `0003-held-touch-outside-popup.patch` when a Slint
release leaves a popup open for a touch that Android cancels. Drop
`0006-keep-the-input-of-a-window-without-the-focus.patch` when a Slint release
keeps the keyboard of a device that is turned while someone writes, and
`0007-run-change-handlers-before-waiting.patch` when one runs these handlers
before it waits. Drop `0008-mouse-is-no-finger.patch` when a Slint release
passes the button of a mouse on once. Drop `0009-marked-word-selection.patch`
when a Slint release keeps a selection made while the keyboard marks a word,
which its main branch didn't in December 2026. Drop
`0010-wait-for-the-keyboards-movement.patch` when one no longer passes on the
end of a movement first. Drop `0012-touches-before-timers.patch` together with
the core's `0026-tell-when-a-text-is-pressed.patch` when one takes the touches
first and a long press goes by the text that was pressed,
`0013-handles-as-in-android.patch` together with the core's
`0027-visible-part-of-a-text-input.patch`, and
`0014-handles-at-the-text-that-shows.patch` together with the core's
`0030-a-text-the-application-draws.patch`. Drop
`0015-handles-beside-right-to-left-text.patch` when one turns the handles for
such text, `0016-a-held-word-without-the-focus.patch` when one selects a held
word before the finger lifts, `0017-magnify-the-letters-at-a-handle.patch` when
one shows a magnifier, `0018-search-key-and-numbers.patch` when one asks for
that key and leaves out what isn't a digit, `0019-when-a-mouse-clicked.patch`
when one tells when a mouse was pressed,
`0020-copy-and-paste-with-formatting.patch` when one leaves these three to the
application and copes with a text that is too large,
`0021-the-cursor-in-the-magnifier.patch` when the cursor stays in sight in one's
magnifier, and `0022-a-held-finger-on-drawn-text.patch` when one leaves a held
finger to an application that draws the text. When no patch is left, because
Flectar Mail also takes Back as a key itself, remove the vendored crate, this
directory, the manifest patch, the root workspace exclusion, the `.gitignore`
and `.gitattributes` entries, the verifier, its CI step, and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the Android lockfile. The
`android:enableOnBackInvokedCallback` attribute in `AndroidManifest.xml` stays
until a Slint release takes one Back press once on Android 16.
