# Slint core patches

Slint 1.19 starts no fling when the operating system asks for less motion
([Slint #13630](https://github.com/slint-ui/slint/pull/13630)). On Android it
takes that from `ValueAnimator.areAnimatorsEnabled()`, which Battery Saver and
the animator duration scale in Developer options turn off as well as Remove
animations. Every list in Flectar Mail then stopped dead where the finger left
the screen, while Android's own lists keep moving: `OverScroller` times a fling
with the frame clock and never reads the animation scale. WCAG counts the
movement of scrolling itself as essential, not as animation to remove.

Slint draws a rounded clip, an opacity or a cached rendering through an
offscreen layer as large as the item, even when only part of it is in view, and
asks the GPU for that texture without checking the device's limit
([Slint #15025](https://github.com/slint-ui/slint/issues/15025)). An item taller
than `max_texture_dimension_2d` fails wgpu validation, which aborts the app.
Flectar Mail keeps tall items out of layers, and the core's layer renderer skips
a layer beyond the limit as a last resort. The limit comes from the OHOS shell
and the desktop GPU path.

Slint 1.19 doesn't scroll a list while a drag hovers near its edge, as browsers
and most toolkits do. Mail dragged onto the sidebar couldn't reach a folder out
of view, unless the user let go and scrolled first.

Slint 1.19 tells the input method nothing about read-only text, while the
Android backend places the selection handles and the text menu from what it was
told last. A long press on a focused read-only `TextInput` selected a word
without handles, and its menu opened in the top left corner of the screen
without Copy.

Slint 1.19 shows an image from a file, from pixels of a fixed size or from an
SVG it renders itself. An image that the application draws at the size it is
shown, as Qt's icon engines do, has no way in. The Apple-style look needs one.
Apple licenses its SF Symbols to an app for the system it runs on, and the
system gives them out as drawings of a point size. So the only symbols that are
both lawful and sharp at every scale are the ones the system draws at the
pixels an icon takes.

Slint 1.19 keeps a single motion preference, which the backend sets from the
system's at startup. On Windows and Android it sets it again whenever a window
gains focus. A choice the application made for itself, as Flectar Mail's No
animations does, lasted only until then.

Slint 1.19 blinks the text cursor for as long as an input has the focus. A draft
left open kept waking the app twice a second to paint it.

Slint 1.19 also repaints an input of which nothing shows. The composer draws its
text and caret itself and keeps such an input over them, for typing and the
input method. Each letter and each blink then painted the whole message area
again.

Slint 1.19 allocates a node for each property that a binding or a drawn frame
reads, and frees all of them when it is evaluated again. That took about 14% of
the UI thread while the pointer moved over the mail list. A binding that reads a
property several times gets a node for each time. That was a quarter of the
13,800 nodes the app held with a message open.

Slint 1.19 leaves a list's rows few of the swipes across them. The list takes a
drag over once it has gone 8 pixels up or down, even when it went much further
sideways. What holds a press back, such as pull to refresh around the list,
does so for 100 ms, and a flick that is over before then reaches the row as a
click. A quick swipe across a message opened it instead, and so did a quick
scroll that started at the top of the list. An open issue upstream has the same
cause ([Slint #6781](https://github.com/slint-ui/slint/issues/6781)).

Slint 1.19 ends a touch that the system takes away, as Android does for its Back
gesture, like one where the finger lifts
([Slint #14876](https://github.com/slint-ui/slint/issues/14876)). What was under
the finger was clicked, and a message swiped far enough was archived.

Slint 1.19 disables the input method when a text field loses the focus and
enables it again for the next one
([Slint #14968](https://github.com/slint-ui/slint/issues/14968)). On an iPhone
the keyboard slides down and up again each time, and everything above it moves
along. In a test on Android 13 it stayed away.

A keyboard the user put away comes back at a tap into its field, as a
`TextInput` asks for it when a finger lifts from it. Flectar Mail draws a
message's text and an event's description itself, over a `TextInput` that never
gets the touches, and Slint 1.19 has no way for an application to ask.

Slint 1.19 forwards one finger as a mouse. When a second one lands, it releases
the button where the first one is. When either of them lifts, it presses the
button where the other one is, and a finger that lifts there as well has
clicked. Brushing the screen with another finger during a scroll opened the
message under the first one, and moving two fingers apart in a message opened
the link under one of them.

Slint 1.19 scrolls to a text input when it gets the focus and when a keyboard
opens, but only when all of it fits. A taller one stays where it is. On a phone
held sideways about 100 pixels are left above the keyboard, so the description
of an event was typed out of sight. As the keyboard goes, Slint scrolls to the
input again, also when someone had scrolled on to read.

Android's long press selects the word at the cursor, so it has to know that the
finger has moved the cursor there. Slint 1.19 only tells the backend where a text
input is, which says little about a text that Flectar Mail draws itself.

Slint 1.19 tells the backend that a text input shows wherever its parent is. In
a `Flickable` that is all of the content, so the round handle that Android hangs
from the cursor stayed on the screen once its line had scrolled away. In a long
message it covered Send.

On iOS every scroll view gives as it is pulled past its edge. A list of Slint
1.19 doesn't at its top, unless the application binds its `content-y`.

What a finger holds should answer after the phone's own time. A `Flickable` that
can scroll keeps a press to itself for 100 ms, and one inside another does so
again. Slint 1.19 doesn't tell what is pressed how long the finger has been down
by then, nor the backend that a text input without the focus is held.

Slint 1.19 never counts two quick taps of a finger as a double click. It starts
a new count when another item is pressed than the one under the last event, and
there is none any more once a finger has lifted. Two taps on a word in a text
input moved the cursor there twice. It also asks for both within 10 logical
pixels, as with a mouse, and a finger often misses that.

Slint also counts by when the application gets to a press. A slow phone gets to
quick clicks late, so three of them could count as one (Mail #1544).

A double click in Slint 1.19 goes by the place of the cursor, which is between
two characters. Where two words touch, as in Chinese and Japanese, the left half
of one took the word before it. Between two words it took both of them. In a
password it took a part, which tells where that has a space or a sign.

Backspace takes back one code point in Slint 1.19. Most emoji have several, so a
flag lost one of its two letters and a family one of its members, and something
else showed in their place.

A finger that drags the cursor along a line soon gets a little above the text.
The cursor then went to the start of that.

On an iPhone Slint 1.19 moves the cursor as soon as a finger comes down on a
text input, also for one that goes on to scroll, and then selects what the
finger goes past. iOS's own text fields wait until it lifts or has been held.

The cursor goes on blinking while a phone's magnifier shows it, so a finger that
rests to look where it is loses sight of it.

On Android a held finger selects the word at the cursor of a text input. Where
an application draws the text itself, the input doesn't know which letter the
finger is on, so it could take the word beside that.

A finger always moves a little while it taps. On a selectable `StyledText` that
selected a letter once the finger was past the middle of one, and the link under
it stayed closed.

The interface fonts of Apple's systems and of Windows 11 have a design for each
size of text. Slint 1.19 never asks for one. It lays every text out in the
design the font has by default, and on an iPhone Skia then draws the letters of
the one for the smallest size into that. The "…" of a line that is cut off is
drawn with the settings of the letters before it, even where it comes from
another font.

## Sources and adaptation

`crates/i-slint-core` is the published 1.19.1 archive, revision
`5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus the patches below. The ninth,
the eleventh, the twelfth, the sixteenth, the eighteenth, the twenty-second, the
thirty-sixth and the thirty-eighth bring Slint's own changes, the others are
ours.

`0001-keep-flings-with-reduced-motion.patch` lets a release fling as
usual while motion is reduced. What stays reduced is the decoration around it.
An axis dragged past its edge goes back at once instead of springing, while the
other axis can still fling. A fling stops at the edge instead of bouncing.
Wheel steps, `scroll-to()` and content that ends up out of bounds still land at
once, as in 1.19. The patch is the change proposed upstream in
[Slint #15151](https://github.com/slint-ui/slint/pull/15151), plus a comment.

`0002-dependency-scanner.patch` lists three dependencies that the release
declares but does not import, so `cargo machete` can scan the crate.

`0003-layer-texture-limit.patch` adds `set_max_layer_dimension()` and
`max_layer_dimension()`. The OHOS shell and the desktop GPU path fill it from
`max_texture_dimension_2d`. `render_layer()` then returns `None` for a larger
layer instead of asking the backend for it, and logs that once. The renderer
draws none of that item's children, which is still better than ending the app.

`0004-box-shadow-texture-limit.patch` applies the same limit to cached box
shadow textures. A drop shadow is otherwise rendered into a texture as large as
the element, so a read-only text view showing a long message could still abort
the app after the layer guard. An oversized shadow is skipped and logged once;
the element and its text remain visible.

`0005-scroll-while-dragging.patch` scrolls a `Flickable` while a drag hovers
within 20 logical pixels of an edge with more content past it. It starts after
200 ms, and the speed grows to 1200 pixels per second on the edge, as in Chrome.
While the content scrolls, the drag is dispatched again, so that a drop goes to
the row that came under the still pointer. The patch is the change proposed
upstream in [Slint #15444](https://github.com/slint-ui/slint/pull/15444), with
the context of 1.19's `WindowInner` fields.

`0006-read-only-selection-updates.patch` adds `read_only` to
`InputMethodProperties`. On Android a focused read-only `TextInput` then sends
its text and selection as updates, as editable text does, though it still never
enables the input method. Other platforms are unchanged. The Android backend's
`0002-read-only-text-menu.patch` places the handles and the menu from these
updates, so the two patches go together.

`0007-drawn-images.patch` adds `Image::from_drawn()` behind the `drawn-images`
feature, which the app turns on with `look-apple` alone. The image holds a
natural size and a closure, and a renderer that asks it for pixels at a size
gets what the closure draws at exactly that size. It rides on the image kind
Slint already renders on demand, an SVG. With the feature, `graphics/image.rs`
takes its `svg` module from `graphics/image/drawn.rs`, which wraps the
unchanged `svg.rs`, so no renderer changes and the Skia renderer on iOS shows
such an image unpatched. The module is declared after the last line of
`image.rs`, so a build without the feature compiles the tokens it compiled
before, at the same lines. A source that draws nothing, or at another size,
shows as fully transparent.

`0008-application-motion-preference.patch` adds
`set_motion_preference_override()`. While it holds a preference,
`motion_preference()` returns that instead of the backend's, so animations and
scrolling follow it. The backend still records what the system reports, and
`None` follows that again, as an application's own setting and
`gtk_settings_reset_property()` work in GTK.

`0009-cursor-blink-timeout.patch` stops the blinking ten seconds after the last
edit or cursor move and leaves the cursor visible, as GTK does with
`gtk-cursor-blink-timeout`. It is adapted from
[Slint #14855](https://github.com/slint-ui/slint/pull/14855), merged after
1.19.1, without its tests.

`0010-unseen-text-inputs.patch` lets the cursor blink in the input with the
focus alone. In 1.19 it also started, and never stopped, when the application
moved the cursor of another input. An input whose text, selection and cursor are
all invisible gets an empty bounding rectangle. It isn't drawn, and the software
renderer repaints nothing when it changes. The other renderers still draw a
frame when its text does. The colors and the cursor width are still tracked, so
it shows as soon as one of them does.

`0011-translations-as-ranges.patch` reads bundled translations from one string
with a table of ranges. It is the core's part of
[Slint #15133](https://github.com/slint-ui/slint/pull/15133), which the code
from the patched compiler needs; see `patches/slint-compiler/README.md`.

`0012-reuse-dependency-nodes.patch` takes the nodes of the last evaluation
first and allocates only those that are missing. It is
[Slint #15230](https://github.com/slint-ui/slint/pull/15230), merged after
1.19.1, without its integration test.

`0013-fewer-function-tables.patch` creates the element of an `if`, and lets go
of a component's items, without passing closures and iterators as trait objects.
Their type is a new one for each component, and as a trait object each has a
table of function addresses. They were over four thousand in the app, and as
with the tables that `patches/slint-compiler/README.md` describes, the dynamic
loader writes them to private memory at each start.

`0014-one-node-per-dependency.patch` adds no node when the newest one in the
property's list is the binding's already. One is enough to notify it, and the
order in which a change reaches the bindings stays the same. `changed` handlers
that wait to run at the same time can run in another order, each with the
values of that moment.

`0015-swipes-in-lists.patch` gives a `SwipeGestureHandler` the drags that go its
way, inside a `Flickable` and around one. A `Flickable` still takes over a drag
that goes mostly along an axis it can pan. One that goes mostly across that axis
is offered to the swipe handlers and `Flickable`s further in first, and the
`Flickable` scrolls when none of them takes it, so a drag that starts sideways
scrolls a plain list as before. A swipe has to go at least as far along its own
axis as across it, where 1.19 asks for half as far. A swipe handler or
`Flickable` further in that would take a drag gets the press as soon as it
would, and not only after the 100 ms a press is held back, which a quick drag
doesn't last. That press keeps its time, from which an inner `Flickable` tells
how fast a flick is. Everything else gets the press when it did before. A
`Flickable` that loses its drag, to one further out or to the system, stays
where it is instead of flinging. Another press ends a swipe as a cancelled touch
does, be it a click of the mouse or a second finger on HarmonyOS. A mouse has no
other part in the swipe of a finger, as Android and HarmonyOS report its button
as a finger as well. Slint's own cases pass as with 1.19, apart from
`input/swipegesturehandler`, which expects an inner handler to miss the moves of
those 100 ms.

`0016-cancelled-touches.patch` ends a touch that the system takes away with an
exit alone, so nothing counts it as a click or a finished swipe, and a press
that is still held back is dropped with it. This is
[Slint #14881](https://github.com/slint-ui/slint/pull/14881), merged upstream
after 1.19 was branched off, without its test case.

`0017-mouse-leaving-during-a-touch.patch` lets a finger go on when the mouse
pointer leaves the window. GNOME hides the pointer once a finger lands, and
winit reports that as leaving. Slint takes it for the end of the touch, so with
the patch before this one that tap would be lost.

`0018-keep-the-keyboard-between-text-inputs.patch` is
[Slint #15048](https://github.com/slint-ui/slint/pull/15048), which Slint 1.20
has. The input method is disabled after a focus change, and only if the new
focus item takes no text, so a phone's keyboard stays up from one text field to
the next. A text input that loses the focus or is pressed puts the word an
input method is still composing into its text. Slint 1.19 did that on Android
alone and dropped the word elsewhere, which cost Korean its last syllable and
Japanese a whole clause. Unlike upstream, the word also replaces the selection
it was typed over when the focus goes to another item. The winit backend's
`0021-end-the-last-text-input-s-composition.patch` goes together with it.

`0019-ask-for-the-keyboard-again.patch` makes `ensure_focus_and_ime()` public,
with which a `TextInput` asks. `src/input_method.rs` calls it once a finger
lifts from a text that the app draws.

`0020-touches-with-two-fingers.patch` lets two fingers click nothing. When a
second finger lands, whatever the first one pressed ends as a cancelled touch
does. The finger that is left after that presses nothing, but it can still start
a drag that a `Flickable` or a swipe handler takes. If neither does after all,
as a list was still moving, its press is cancelled. While such a drag is on,
other fingers have no part in it, so it neither ends nor flings when one lands,
and a swipe goes on as well. A pinch can't begin during a drag then. Flectar
Mail has none. Slint waits for the release of a press that an open menu blocked.
A cancelled one has none, so the next press ends the wait, and its tap isn't
lost. Fingers that pinch over a `TouchArea` left it hovered, as it ignores a
pinch and never heard of its end. They don't hover over it now, while the mouse
still does during a pinch on a trackpad. The touches on a window that hides end
as cancelled ones do, since no event ends them. The OHOS shell doesn't use
Slint's touch input. It sends each finger as a press of its own, and those still
click.

`0021-quick-drags-over-a-scroll-bar.patch` lets a quick drag that starts on a
`TouchArea` without a `clicked` handler reach what is behind it. With the
fifteenth patch alone any area ends the search for what takes the drag, so while
a list could be pulled down, a flick or a swipe that began on its scroll bar did
nothing. The area gets the press first and usually keeps it. One that is no
longer enabled by the end of its `pointer-event` leaves it to what is behind, as
our scroll bars do with a finger. A finger that is left over from two starts no
drag there, as the area may keep its press.

`0022-measure-text-again-after-a-new-surface.patch` is the part of
[Slint #15414](https://github.com/slint-ui/slint/pull/15414), merged upstream
after 1.19 was branched off, for a cache that is emptied as a whole. Skia does
that with the text it has measured each time Android gives the app a new
surface, and FemtoVG when Wayland takes a hidden window away. Layouts measured
before then missed every later change of that text, so an app that came back
from the background cut a new label to the size of the old one.

`0023-hover-after-scrolling.patch` looks again what is under the mouse once a
wheel's or a touchpad's scrolling has come to rest. Slint looks right after the
event, but the content then moves for a while, and a list makes its new rows
after that. So a row stayed lit up that the mouse was no longer over. Slint's
main branch still does this.

`0024-keep-a-step-of-the-wheel-in-view.patch` scrolls no further with one step
of a mouse wheel than what is in view, so that nothing is skipped in a small
field or with a high number of lines. Where Windows is set to scroll one screen
at a time, this makes it a page of the list. Slint's main branch has no such
limit.

`0025-text-inputs-above-the-keyboard.patch` brings the line with the cursor into
view where the whole input doesn't fit, when a keyboard opens, when the window
changes its size beside one, and when the application or the Tab key gives an
input the focus. A press leaves the content where it is, also one for which the
application gives the input the focus itself. A right click can leave the cursor
out of view. A `Flickable` inside another one scrolls to the line first, and the
outer one then to as much of the input as the inner one shows. Only the
outermost has less room for the keyboard, since it scrolls the others above it.
An application can lay out its page for the keyboard in a `changed` callback, so
that callback runs before the content scrolls. A keyboard that goes hides
nothing, so the content stays where it is. Android does the same. It pans a
window behind the keyboard to the rectangle that the focused view names, which
for a
[`TextView`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/TextView.java)
is the line of the cursor, and a
[`ScrollView`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/ScrollView.java)
whose room changes goes back to a field only if it was in view.

`0026-tell-when-a-text-is-pressed.patch` tells the backend that a press has moved
the cursor of the focused text input to where it was. An application that draws a
text itself can say the same. The Android backend's
`0012-touches-before-timers.patch` goes together with it.

`0027-visible-part-of-a-text-input.patch` tells the backend which part of a text
input shows, between all that clips it and above an on-screen keyboard, also
when a page gets lower around an input that stays where it is. The Android
backend's `0013-handles-as-in-android.patch` goes together with it.

`0028-lists-give-at-their-top-on-ios.patch` lets a list on iOS keep the offset
it is pulled to. The `Flickable` it lies in brings it back when the finger
lifts.

`0029-a-finger-that-stops-a-glide.patch` leaves a finger that comes down while
the content of a `Flickable` glides to the `Flickable`, which stops. Otherwise
that finger also taps what happens to be there, or Android's long press selects
a word there. Android's own lists keep such a finger to themselves
([`RecyclerView`](https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/recyclerview/recyclerview/src/main/java/androidx/recyclerview/widget/RecyclerView.java),
[`ScrollView`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/ScrollView.java)),
and iOS drops a tap that interrupts a scroll view's deceleration
([WebKit](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/ios/WKContentViewInteraction.mm)).
While the content goes back from beyond an edge a tap still counts, as on iOS.
Where an edge cuts a glide short a finger may be on its way already, so for
300 ms it doesn't tap there either. Android's lists take such a finger while
their edge still stretches
([`EdgeEffect`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/EdgeEffect.java)).
A glide runs by the clock, also while the application is too busy to draw. The
finger then stops the content where the last frame showed it. A `Flickable` or
`SwipeGestureHandler` around the gliding one doesn't hold that finger back
first, so the content stops at once.

`0030-a-text-the-application-draws.patch` lets an application that draws a text
itself, with an unseen text input over it, say where the selection starts and
ends and which letter is at a place. Such an input lies where its cursor is at
the one drawn, and its other letters are elsewhere. So Android's handle at the
start of a selection hung beside the word, and took letters away from the finger
that dragged it. In an input's own text it reports each end beside the letter
that is selected there, as Android's own handles hang. With an Arabic word in an
English line both hung on the same side of it. The Android backend's
`0014-handles-at-the-text-that-shows.patch` goes together with it.

`0031-a-late-swipe.patch` goes by the times at which a finger pressed and moved,
where the backend knows them, as the Android backend does. A `Flickable` takes a
drag back from what was pressed in it only in the first half second, and it
counted that by the application's clock. One that was busy in between got to the
swipe too late, and the content stayed where it was.

`0032-glide-after-a-swipe-on-a-touchpad.patch` lets a list on a Linux desktop
glide on after a swipe on a touchpad as other applications do. That is GTK 4's
glide, a quarter of what the swipe covers in a second, and on KDE the one that
[Kirigami](https://invent.kde.org/frameworks/kirigami/-/blob/master/src/wheelhandler.cpp)
has had since Frameworks 6.16, which starts at 2.5 times the speed of the fingers
and loses 10,000 pixels a second each second. Android's glide, which touches
keep, grows faster than the speed, and with the distances of slint-winit's patch
0030 a quick swipe would run through thousands of pixels. A Mac sends its own
glide.

Kirigami's distance and time follow Slint's curve, so that glide starts 1.18
times as fast as there and ends more gently. Kirigami also measures the speed
from the first of the last events to the last of them, which comes out up to a
fifth higher, and glides when the fingers rested before they lifted. Both stay
as they are here.

Swipes one after the other add up as in GTK 4. The next swipe gets some of the
speed that is left of the last one, unless it goes the other way or is slower
than a third of that. What counts is the speed that GTK's glide would still
have, as it slows by e^(-4t) and ours ends after 590 ms. Somebody who swipes
every 0.6 s would otherwise glide a third shorter than in GTK. In Kirigami nothing
adds up.

The speed is measured as in
[GTK 4](https://gitlab.gnome.org/GNOME/gtk/-/blob/main/gtk/gtkeventcontrollerscroll.c),
by all motion of the last 150 ms and the time from there until the fingers lift.
Slint's tracker takes the last three steps and counts a missing one as none, so a
flick of three events hardly glided. The times are those at which the fingers
moved, which slint-winit's patch 0033 tells. Slint took the time at which it got
to an event. Those that waited while the application was busy were then a moment
apart, and one flick in a mail list went 27,000 pixels where others went 500. The
tests are in `tests/wheel_step.rs`.

Slint has parts of this, but none in 1.19.1.
[slint#15678](https://github.com/slint-ui/slint/pull/15678), merged on 21 December
2026, passes the time of an event to the Flickable.
[slint#15680](https://github.com/slint-ui/slint/pull/15680), still open, has GTK's
measure and glide, and swipes add up there too.

`0033-a-pasted-line-without-its-end.patch` leaves out the line breaks at the ends of
what is pasted in a `TextInput` of one line. It made a space of each, so that a word
copied with its line was looked for with a space after it.

`0034-emoji-before-text-fonts.patch` asks the font for emoji before the fonts
for text for a character that is an emoji by itself or followed by U+FE0F, and
not for one followed by U+FE0E
([UTS #51](https://www.unicode.org/reports/tr51/#Presentation_Style)).
The fonts for text were asked first. Segoe UI and Arial have a heart of their
own, DejaVu Sans has faces, and these stayed black.

`0035-what-a-finger-holds.patch` tells the application how long ago a press
reached the window, and the backend which text input is pressed. On Android an
input gets the focus only as a finger lifts from it. A word held in it is
selected before that, and not selected any more if the touch is taken away. The
Android backend's `0016-a-held-word-without-the-focus.patch` goes together with
it.

`0036-two-taps-of-a-finger.patch` counts by the item that held the last press.
This is [Slint #14830](https://github.com/slint-ui/slint/pull/14830), which
Slint 1.20 has, without its test cases. The presses that our own patches pass on
count in the same way. A finger's second tap may be up to 40 logical pixels
beside the first, which is ours.
[Android's own fields](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/view/ViewConfiguration.java)
allow 100 and
[HarmonyOS](https://github.com/openharmony/docs/blob/master/en/application-dev/reference/apis-arkui/arkui-ts/ts-basic-gestures-tapgesture.md)
60, and a text field of iOS took them up to 55 apart in a simulator. On a link
in a `StyledText` a tap right after one that missed it is the first of a new
count and opens the link, which
[every tap does on Android](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/text/method/LinkMovementMethod.java).

`0037-when-a-press-was-made.patch` counts by the time that the backend tells
with a press, as Android's own
[`GestureDetector`](https://developer.android.com/reference/android/view/GestureDetector)
does. A touch has had one in Slint 1.19 already. How a backend tells that of a
mouse is from [Slint #15678](https://github.com/slint-ui/slint/pull/15678),
which Slint 1.20 has, without its part for wheels. An application that counts
the taps on a text it draws itself can ask for the time of the last press.

`0038-the-word-under-the-pointer.patch` goes by the character that was hit. This
is [Slint #15497](https://github.com/slint-ui/slint/pull/15497), which Slint
1.20 has, without its test cases and without its part for renderers that lay out
no text of their own. The rest is ours. Spaces or a sign between two words are
selected by themselves, as in the text fields of macOS and GTK, and a finger,
which isn't as exact, takes the word beside them. Behind the end of a line that
wraps this is the last one in it, as in Android's own fields. A password is one
word, as in the fields of phones and computers. On Windows Slint 1.20 also takes
the spaces after a word
([Slint #15512](https://github.com/slint-ui/slint/pull/15512)), which isn't
here.

`0039-backspace-takes-a-whole-emoji.patch` takes back what was typed last. An
emoji, a flag and a keycap go as a whole, and so does a line end of two
characters. An accent that was typed after its letter or digit still goes alone.
Android's own text fields do the same
([`BaseKeyListener`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/text/method/BaseKeyListener.java)).

`0040-text-without-spare-room.patch` keeps the layout of a text on the screen
in exactly the room it takes. Parley's lists grow by doubling while a text is
shaped and its lines are broken, and its layouts stay in the cache with what
they didn't use. A short text took 5018 bytes and takes 2923. Only a text whose
number of lines changed is copied, not one that is drawn again.

`0046-the-design-for-a-texts-size.patch` asks Apple's and Windows' own interface
fonts for the design for the size of a text (`opsz`), as both systems do by
themselves
([Apple](https://developer.apple.com/design/human-interface-guidelines/typography),
[Microsoft](https://learn.microsoft.com/windows/apps/design/signature-experiences/typography)).
Apple's goes by the logical size, as the tracking does with the patch in
`patches/parley`. There every text asks for it, since the system's font also has
the letters that a font asked for by its name lacks. DirectWrite takes three
quarters of the size for Segoe UI Variable, which is the size in points. Its own
widths show so for 21 sizes from 9 to 68, in regular and semibold. The renderer
gets the variation with each run of letters in a font that has the axis, since
Skia otherwise takes a value of its own. The "…" of a line that is cut off keeps
what its own font was asked for.

`0066-a-pasted-password-without-line-breaks.patch` also leaves out the line
breaks in the middle of what is pasted in a password field, as
[HTML](https://html.spec.whatwg.org/multipage/input.html#password-state-(type=password))
does. Each became a space, which the password doesn't have. The hints for the
input method tell a password that is shown. Other fields still get the space.

`0072-change-handlers-as-a-window-resizes.patch` runs the change handlers once
as soon as a window has its new size. The next frame creates the elements for
that size before it runs the handlers, and an `if` that no longer holds drops
its element there, with the focus. winit's Linux backends deliver the size and
the frame in one go, so a handler came too late to see what had the focus. A
window that is resized from a change handler, or while its properties are
evaluated, leaves the handlers for the next round, and none runs inside itself.

`0041-a-finger-above-the-text.patch` keeps it in the first line, as the text
fields of iOS and Android do
([`TextView.getLineAtCoordinate`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/TextView.java)).
A mouse above the text still goes to its start.

`0042-text-input-on-ios.patch` is the core's part of the winit backend's
`0046-ios-text-input.patch`. A finger moves the cursor of a text input as it
lifts, or takes it along once the backend says that it has been held. One that
goes on before that, or that came down on the selection, leaves the text as it
is. So does one that comes down while something is being composed, as the
backend moves the cursor inside of that. The backend hears that an item or the
window is about to lose the focus, as iOS's keyboard may still have the last
word there to correct. That word still goes to an item that was hidden just
before, and what is due then waits until it is there. The application may move
the focus as it hears of it. For a window that becomes inactive this is also
[Slint #15716](https://github.com/slint-ui/slint/pull/15716), which is still
open. The backend can ask where the cursor would be at any place of a text. An
application that draws the text itself answers that too, as with the thirtieth
patch. It can also ask where the cursor is in what is being composed, and say
that it keeps the formatting of what is pasted, so that a menu at the text
leaves pasting to the application, or that it answers a tap with something of
its own, so that the menu stays away. And the backend can ask whether a finger
that comes down goes on with the tap before, so that both go by one count.

`0043-the-cursor-in-a-magnifier.patch` lets a backend keep it in sight for that
time, as in Android's own text fields (`updateMagnifier` in
[`Editor`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/Editor.java))
and in those of iOS 27.2, where it was seen. An application that draws the
cursor itself can follow that. Slint 1.20 has the same for a magnifier of its
own on Android ([Slint #14827](https://github.com/slint-ui/slint/pull/14827)),
which an application can't follow. The blinking's timer asks whether it was
stopped, as one that is due together with the timer that stops it still runs
once.

`0044-a-held-finger-on-drawn-text.patch` leaves the word to such an application,
which selects it once the finger has been held. It then tells the backend, which
can keep the menu back until the finger lifts.

`0045-a-finger-moves-as-it-taps.patch` selects nothing until the finger has gone
as far as a `Flickable` asks for before it scrolls, which is 8 logical pixels
and 10 on iOS. Android's views take
[8 as well](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/view/ViewConfiguration.java).

`0095-a-window-told-its-size-again.patch` leaves the content where it was
scrolled to when a window is told the size that it has already. Each such event
brought the focused item into view. winit sends one on iOS whenever a view is
added to the window's or taken away again, which the application does for a menu
of UIKit's. So a form went back to the field with the cursor as a menu further
down opened. Slint's main branch still does so on 2 January 2027.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched crate.

## Verification and removal

```sh
python3 scripts/verify-slint-core.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate and
that their lockfiles resolve it locally for Slint 1.19.1.

Slint 1.20 has the changes of the eleventh, the twelfth, the sixteenth, the
eighteenth and the twenty-second patch, and of the thirty-sixth and the
thirty-eighth all but our own rules. The thirteenth, the fourteenth and the
one for text without spare room only save memory and time, and don't have to
outlive the others. When a Slint release
keeps flings with reduced motion, scrolls a `Flickable` for a drag near its
edge, reports a reliable layer texture limit, places the Android text menu of
read-only text, shows an image the application draws at the size it takes, lets
the application choose its own motion preference, stops blinking the text cursor
after a while, doesn't repaint an input of which nothing shows, gives a list's
rows the swipes across them and a list the quick drags over its scroll bar,
keeps a touch when the mouse pointer leaves, lets the application ask for the
keyboard, clicks nothing with two fingers, gives the hover to what is under the
mouse after scrolling, keeps a step of the wheel in view, keeps the cursor's
line of a tall text input in view, leaves the content alone in a window that
keeps its size, tells the backend when an input is pressed
and which part of it shows, lets a list on iOS give at its top, taps nothing
with a finger that stops a list, takes a swipe by the finger's own times, tells
how long ago a press was and which input it is on, asks the application where
the text is that it draws itself, places each end of a selection beside its own
letter, pastes a line without its line break and a password without any, asks
the font for emoji first for an emoji, asks a system's interface font for the
design for a text's size, takes a finger's second tap beside the first, counts
clicks by when they were made, selects what is between two words by itself,
takes back a whole emoji with Backspace, keeps a finger above a text in its
first line, moves the cursor on iOS as a finger lifts, keeps it in sight in a
magnifier, leaves a held finger to an application that draws the text, selects
nothing as a finger taps and glides after a touchpad as other apps do
(the times of patch 0032 can go before that, once a release has slint#15678 and
its winit backend passes the time, which master doesn't yet, and GTK's measure
and glide with slint#15680, though KDE's glide isn't in either), remove the
vendored crate, this directory, the three manifest patches, the root workspace
exclusion, the `.gitattributes` entry, the verifier, its CI step, and its
paragraph in `THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`.
