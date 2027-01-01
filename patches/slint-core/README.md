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

Slint 1.19 shows an interface from left to right only
([Slint #2294](https://github.com/slint-ui/slint/issues/2294)). For Arabic an
application has to place everything by hand a second time.

It puts a value into a translated text as it is. An Arabic name in an English
sentence then changes places with a number or a bracket next to it, and so does
an English name in an Arabic one.

It also puts every paragraph of a text field on the left, one in Arabic as well,
although `start` is documented to depend on the direction of the text. The left
arrow key goes to the letter before in every text, which is on the right in
Arabic ([Slint #7841](https://github.com/slint-ui/slint/issues/7841)).

A text with `letter-spacing` has that space between the letters of an Arabic
word as well. They join, so it tears them apart.

What a finger holds should answer after the phone's own time. A `Flickable` that
can scroll keeps a press to itself for 100 ms, and one inside another does so
again. Slint 1.19 doesn't tell what is pressed how long the finger has been down
by then, nor the backend that a text input without the focus is held.

## Sources and adaptation

`crates/i-slint-core` is the published 1.19.1 archive, revision
`5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus the patches below. The ninth,
the eleventh, the twelfth, the sixteenth, the eighteenth and the
twenty-second bring Slint's own changes, the others are ours.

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

`0040-text-without-spare-room.patch` keeps the layout of a text on the screen
in exactly the room it takes. Parley's lists grow by doubling while a text is
shaped and its lines are broken, and its layouts stay in the cache with what
they didn't use. A short text took 5018 bytes and takes 2923. Only a text whose
number of lines changed is copied, not one that is drawn again.

`0060-an-interface-from-right-to-left.patch` adds
`mirroring::set_right_to_left()`, which shows the interface the other way around.
`ItemRc::geometry()` changes the sides over. Painting, hit testing, clipping,
repainting, accessibility and the places of popups and of the input method all
take where something is from there. Layouts, bindings and `.slint` files go on
counting from the side where the interface starts, as with `FlowDirection` in
[WPF](https://learn.microsoft.com/en-us/dotnet/desktop/wpf/advanced/bidirectional-features-in-wpf-overview)
and with [mirrored
windows](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#window-layout-and-mirroring)
in Windows. What their code asks for is turned back for them, such as the
pointer's place, the arrow keys, `absolute-position` and the safe area. A
renderer asks an item for its corners, its gradient and the side of its text
without saying where the item is, so those are turned while it is drawn. No
renderer changes for this, so FemtoVG and Skia draw it unpatched. A page that the
application lays out itself counts from the left in every language. An element
with `cache-rendering-hint: false` keeps the sides of what is inside it. That is
the property's default, so Slint's own tools take such a file as well. Such an
element shows nothing itself, so only what is inside it is painted again when it
moves. A popup hangs at the corner where the interface starts, so an open one
follows when it or its window gets another width. A drop shadow's offset, what a
`Path` draws, the pixels of an image, transforms, conic gradients and a gradient
that fills the window stay as they are. A text that starts at the right edge of
its input has the cursor past that edge, where it would be cut off, so the cursor
is drawn inside of the input. That is all that changes from left to right. The
cursor also shows there at the end of a line that is full, and at the edge where a
text goes on beyond its input. The winit backend's
`0069-accessibility-from-right-to-left.patch` goes together with it.

`0061-values-of-translated-texts.patch` puts the marks of
[Unicode's bidirectional algorithm](https://www.unicode.org/reports/tr9/) around
each value of `@tr` that has letters from right to left, as
[MessageFormat 2](https://www.unicode.org/reports/tr35/tr35-messageFormat.html#default-bidi-strategy)
does. In an interface from right to left it does so for every value with letters.
A value of digits, such as a number or a time, never gets any. So an English
sentence has none until an Arabic name is in it. An Arabic sentence that starts
with an English name gets the mark that has it start on the right. `isolate()`,
`follow_interface()` and `format_translation()` are public for lines that the
application puts together itself, also on a thread without a window.
`set_count_digits()` gives the counts in `@tr` the digits of the language, such
as those of most Arabic countries. What the application writes itself calls
`track_translations()`, so that it's written again in another language.

`0062-long-texts-on-their-own-side.patch` puts each paragraph of a `TextInput`
with several lines on the side its letters start from, where its
`horizontal-alignment` is `start`. An empty line or one of digits goes with the
one above that has letters, or else with the first one below, as in GTK. Without
any letters the text stands where the interface starts, and so does a field of
one line. A text that wraps does this too inside an element that keeps its sides.
A `TextInput` in such an element lies over an email that the application draws. An
email shows a line of digits at the left, so only an empty line goes with the one
above there. The cursor of an empty text on the right is at the very edge, and that
of a centered one in the very middle. It was the width of a space to the left,
which is what the text library lays out for an empty text.

`0063-arrow-keys-in-text-from-right-to-left.patch` moves the cursor of a
`TextInput` to the side its arrow key points to. It only acts on a paragraph with
letters that go from right to left, and on one without letters that goes with
such a paragraph. Where an Arabic word stands in an English line, the gap between
the two is beside two places in the text, and each of these is beside a second
gap, so an arrow could go back and forth between them. Here each gap of a line
has one place in the text and each place one gap. The gaps at both ends have the
line's start and end, and one between two directions has the place in the text
that the other is set into, as
[in Android](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/text/TextLine.java).
A selection is left at the end on the side of the arrow. With Shift an arrow goes
on in the order of the text, so that each press selects one letter more or one
less, as in Chrome, Safari and Firefox. Home, End and a press beside a line go to
the line's own ends, and on a Mac so does Command with an arrow, by its side. By
word the cursor goes on in the order of the text, which leads to the left in a
paragraph from right to left, as in GTK and Qt. Between two paragraphs of
different directions an arrow leads back to where it came from, as in GTK, Qt and
Android. The keys that delete go on by the order of the letters. In a wrapped
line with both directions the cursor also shows on the line it is in, where the
text library took the one above or below.

`0064-joined-letters-stay-together.patch` leaves letters that join out of a text's
`letter-spacing`, as
[CSS Text](https://drafts.csswg.org/css-text-4/#cursive-tracking) asks. The space
between two such words still gets its share. The text library of Slint 1.20 does
this itself ([parley #1001](https://github.com/linebender/parley/pull/1001)).

`0065-a-mixed-line-cut-where-its-text-ends.patch` shortens a line with letters in
both directions after the letters that fit, in the order of the text, and closes
the gap that this leaves, as
[Pango](https://gitlab.gnome.org/GNOME/pango/-/blob/main/pango/ellipsize.c) and
[Android](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/text/StaticLayout.java)
do. Slint cuts at the edge of the box, which in an Arabic line can be the start
of an English name.

`0066-a-pasted-password-without-line-breaks.patch` also leaves out the line
breaks in the middle of what is pasted in a password field, as
[HTML](https://html.spec.whatwg.org/multipage/input.html#password-state-(type=password))
does. Each became a space, which the password doesn't have. The hints for the
input method tell a password that is shown. Other fields still get the space.

`0067-a-direction-that-the-application-knows.patch` lets the application say
which way a text reads, as Unicode's algorithm
[allows](https://www.unicode.org/reports/tr9/#HL1). The first letter tells it
otherwise, and in an answer to an Arabic message that is the "R" of "Re:".
`set_text_direction()` takes a function that is asked about each text of one
paragraph and each value of `@tr`. In a longer text every paragraph goes the way
of its own first letter.

`0072-change-handlers-as-a-window-resizes.patch` runs the change handlers once
as soon as a window has its new size. The next frame creates the elements for
that size before it runs the handlers, and an `if` that no longer holds drops
its element there, with the focus. winit's Linux backends deliver the size and
the frame in one go, so a handler came too late to see what had the focus. A
window that is resized from a change handler, or while its properties are
evaluated, leaves the handlers for the next round, and none runs inside itself.

`0078-the-cursor-beside-what-is-typed.patch` keeps the cursor of a `TextInput`
beside the letter that was typed last, as Firefox does, also while an input
method is at a word. After Backspace it is beside the letter that the next one
deletes. Slint puts the cursor in front of the next letter of the text, which is
at the far side of a word that goes the other way. This only acts on a paragraph
with letters that go from right to left. Where a line wraps, the cursor still
goes on below. In every text the window of an input method opens where its word
starts, also when the word begins a new line.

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
eighteenth and the twenty-second patch, and of the one for joined letters. The
thirteenth, the fourteenth and the one for text without spare room only save
memory and time, and don't have to outlive the others. When a Slint release
keeps flings with reduced motion, scrolls a `Flickable` for a drag near its
edge, reports a reliable layer texture limit, places the Android text menu of
read-only text, shows an image the application draws at the size it takes, lets
the application choose its own motion preference, stops blinking the text cursor
after a while, doesn't repaint an input of which nothing shows, gives a list's
rows the swipes across them and a list the quick drags over its scroll bar,
keeps a touch when the mouse pointer leaves, lets the application ask for the
keyboard, clicks nothing with two fingers, gives the hover to what is under the
mouse after scrolling, keeps a step of the wheel in view, keeps the cursor's
line of a tall text input in view, tells the backend when an input is pressed
and which part of it shows, lets a list on iOS give at its top, taps nothing
with a finger that stops a list, takes a swipe by the finger's own times, tells
how long ago a press was and which input it is on, asks the application where
the text is that it draws itself, places each end of a selection beside its own
letter, pastes a line without its line break and a password without any, asks
the font for emoji first for an emoji, glides after a touchpad as other apps do
(the times of patch 0032 can go before that, once a release has slint#15678 and
its winit backend passes the time, which master doesn't yet, and GTK's measure
and glide with slint#15680, though KDE's glide isn't in either), shows an
interface from right to left, keeps the values of a translated text apart from
its words, puts the paragraphs of a long text on their own side, moves the
cursor to the side of its arrow key in text from right to left, cuts a line with
both directions where its text ends and lets the application say which way a
text reads, remove the vendored crate, this directory, the three manifest
patches, the root workspace exclusion, the `.gitattributes` entry, the verifier,
its CI step, and its paragraph in `THIRD_PARTY_NOTICES.md`. Then update the
three lockfiles and `packaging/flatpak/cargo-sources.json`.
