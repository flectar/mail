# Slint winit backend patches

## Wayland file drops

Slint 1.19 still runs on winit 0.30, which doesn't report files dragged onto a
window on Wayland. Files dragged from a file manager onto Flectar Mail did
nothing there, in the Flatpak too. The clipboard's own data device takes those
drags instead (see `patches/smithay-clipboard/README.md`), and this patch hands
them to the window as the `HoveredFile`, `HoveredFileCancelled` and
`DroppedFile` events winit gives on other platforms. Slint's own winit 0.31
branch reports them natively.

## Smooth and tear-free frames on Windows

In CPU mode on Windows, scrolling tore (Mail #343). In about a quarter of the
frames of a recording, the top of the window showed the new frame and the
bottom the previous one, with the line slowly moving. Animations didn't run
smoothly either. Two causes add up.

Softbuffer blits each frame into the window with GDI. Since Windows 7, GDI
draws straight into the surface that DWM composes from, and nothing marks the
end of a frame, so a composition during the blit shows half of each. A swap
chain hands DWM complete frames, which is why GPU mode never tore. Chromium's
software output and Firefox's software WebRender present CPU-rendered frames
through a DXGI swap chain for this reason, and GTK can too.

The frame throttle also started a frame every whole number of milliseconds
from the monitor's refresh rate, every 16 ms at 60 Hz instead of every 16.67
ms. Frames slipped against the display by about 0.67 ms each, so every 25th one
was shown twice or not at all, and the blits kept passing through DWM's
compositions.

## Smooth software frames on macOS

In CPU mode on macOS, scrolling a list stuttered, while GPU mode was smooth.
Softbuffer's Core Graphics backend allocates a new window-sized buffer for each
frame, wraps it in a `CGImage` that the window server uploads whole, reports a
buffer age of 0 and ignores the damage. Slint therefore drew every pixel of the
window for every frame: on a Retina screen about 6 million pixels, 24 MB, in
the 8.3 ms that a 120 Hz frame has.

## Windows that fit the screen

winit creates a window at the default position with the default size and only
then gives it the size Slint asks for. Windows cascades that position off the
top left of a monitor for a window of the default size, so a window sized for a
larger screen opened partly below the screen edge or behind the taskbar
(Mail #433). The main window asks for 1320 by 800 logical pixels. That is
taller than a 1366 by 768 screen, and at 125% scale on a 1920 by 1080 screen it
leaves no room for the offset Windows places it at. Its client area also came
out taller than asked by the caption, because winit adds a standard frame to
the size and Flectar Mail's window draws its own title bar. The bottom of the
window, with the last rows of the mail list, stayed out of reach until the
window was moved. In alpha.7 that part also stayed white once the window was
moved onto the screen, which Slint 1.19 and the DXGI presenter fixed.
Microsoft's guidance for window placement is to move such a window until all
of it is visible on its monitor, and to shrink a resizable window that is
larger than the monitor until it fits. Chromium sizes its first window to the
work area in the same way.

## Windows that come back from the tray

Flectar Mail destroys its window when it goes to the tray (`src/desktop.rs`),
and Slint creates it again on show at its preferred size. The size the user
gave the window was lost, and so was the size a maximized window goes back to
when restored. On Windows Server 2025, a window closed from the taskbar while
minimized came back at -32000, -32000, the position Windows parks minimized
windows at, off every screen, until patch 0005 moved it. Slint's main branch
does the same, creating every window at its preferred size. Microsoft's
guidance for redisplayed windows is to show them with the size, location and
state they had, and to move or resize them only when the monitor configuration
no longer allows that.

## Windows that open at the size they had

Flectar Mail gives its main window the size it had when it was last closed
(Mail #254), as Slint's `set_size` before the window is shown. That size is the
client area's, and winit makes a frame for it with a caption. Flectar Mail's
window draws its own title bar, so on Windows its client area came out taller
than the saved size by the caption and the top border, the same as for the
preferred size before patch 0005, and it grew by that much at every start.

## A window icon only where one is shown

Slint reads a window's `icon` on every system and decodes it for winit. Only
X11 and Windows show an icon that a window sets. macOS, Wayland and the mobile
systems take it from the application, and winit drops one set there. Flectar
Mail's window icon is 256 by 256 pixels, so on those systems 256 KiB of pixels
stayed in memory for as long as the app ran without ever being shown.

## A full-size SVG window icon

Where the icon is shown, a raster icon's decoded pixels stay in Slint's image
cache for as long as the app runs, 256 KiB for Flectar Mail's 256 by 256 PNG.
An SVG icon keeps only its parsed tree, about 4 KiB, but Slint draws it at 64
logical pixels for winit, and X11 window switchers show the icon at up to 256
pixels. Drawn from its SVG at 256 pixels, the icon has the same pixels as the
PNG, which the same resvg drew from the same SVG.

## A window icon drawn once

Drawing the SVG icon at that size takes a few milliseconds. Slint drew it for
the attributes of a window shown before the event loop runs, as an
application's first window is, and drew it again to make the window from them.

## Maximized windows across scale changes

When the display scale changed while Flectar Mail was maximized on Windows, the
app crashed in CPU mode, and a change to a lower scale un-maximized the window
(Mail #777). Slint keeps a window's logical size until winit reports a resize,
as a TODO in its handler notes. On Windows, winit keeps the size in pixels of a
maximized or full screen window, so no resize followed, and the window item
kept its logical size from the old scale factor. At a higher scale it needed
more pixels than the surface has, which the software renderer's size check
rejects. At a lower scale it was smaller than the window, so Slint resized the
window to it, which un-maximized it.
[Slint #15092](https://github.com/slint-ui/slint/issues/15092) describes the
same gap after a size set before showing. Its fix, in Slint 1.19.1, left this
case open.

## The accent menu of a held key

On macOS, the letter picked from a held key's accent menu replaces the letter
typed before the cursor. AppKit gives the range to replace in the text input's
text, so the patched winit (see `patches/winit/README.md`) takes the text
around the cursor from the application and reports the range as
`Ime::DeleteSurrounding`, as winit 0.31 does.

## The material behind a window on Windows

Windows 11 draws a material behind a window that asks for one, Mica for a
window that stays open, and shows it where the window's own pixels are clear.
The Windows-style look stands on it (`docs/design-system.md`, Choosing a
look). Slint makes its windows on Windows transparent, and a GPU renderer
presents their frames with their alpha, through a swap chain made for
composition. In CPU mode a frame's clear pixels came out black: the window's
own swap chain has no alpha, and neither have GDI's blits.

## AppKit's sidebar under a window on macOS

macOS draws the material of a sidebar itself, in a view of AppKit's. The
Apple-style look puts that view under what Slint draws in the window
(`src/platform/system_sidebar.rs`) and leaves the window's background clear
there. In CPU mode those clear pixels came out black, since a frame's alpha is
dropped, as softbuffer drops it. Slint also makes a window with such a
background see-through, so the desktop showed through the sidebar. AppKit's own
windows stay opaque under a sidebar: the material samples what is behind the
window itself, and the window keeps its ground, its shadow and its resizing.

## Dictation on macOS

On macOS, Dictation's shortcut did nothing in Flectar Mail (Mail #899). AppKit
starts Dictation from its shortcut only through the Start Dictation item, which
it adds, with Emoji & Symbols, only to a menu that holds the standard editing
actions. Slint's default menu bar has only the application menu. Dictation
also needs winit to report where the cursor is, which the patched winit does
(Mail #761).

## Line ends on the Windows clipboard

Text on the Windows clipboard ends its lines with CRLF, as the system's
standard clipboard formats have it, and Slint took it as it was. Text pasted
into a text input kept a CR at the end of each line. Flectar Mail's composer
laid out each CR as a line end of its own, so the caret and clicks landed on
the wrong lines. Text copied from a text input had only LF line ends, without
the CRs Windows apps expect. Qt's Windows clipboard support converts the line
ends in both directions.

## Translucent areas of a window

A page that fades in, the veil behind a dialog and the inside of a rounded
rectangle blend one color into whole rows of the window's pixels. Slint 1.19
takes each pixel apart and puts it together again, which the compiler vectorizes
only with many extra steps. That took a fifth of the UI thread's time while
switching between mail and Settings in CPU mode.

## Less work while accessibility is on

Once a program on Windows has asked for the accessibility tree, the backend
built the whole tree again in every frame that made or dropped an element, as
scrolling the message list does
([Slint #3867](https://github.com/slint-ui/slint/issues/3867)). At 1920 by 1080
pixels a frame of that scroll took 15 to 17 ms of processor time instead of 2 to
4 ms. The list kept its 64 frames a second there.

## Text input on iOS

winit takes text on iOS from a view that answers
[`UIKeyInput`](https://developer.apple.com/documentation/uikit/uikeyinput),
which Apple gives "only a small subset" of its keyboards and languages. Chinese
couldn't be typed
([Slint #14032](https://github.com/slint-ui/slint/issues/14032)), a password had
the same keyboard as any other text, and a finger couldn't cut, copy or paste
(Mail #1039).

## Sources and adaptation

`crates/i-slint-backend-winit` is the published 1.19.1 archive, revision
`5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus the patches below.
`0001-dependency-scanner.patch` lists five dependencies that the release
declares but does not import, so `cargo machete` can scan the crate. The others
are ours.

`0002-wayland-file-drops.patch` gives the clipboard a drop handler that sends
each drag to the event loop, which finds the window by its Wayland surface and
dispatches the winit events. For a drop with a document portal key, the handler
asks the FileTransfer portal for files a sandboxed app can read.

`0003-frame-pacing-on-the-compositor-clock.patch` computes the throttle's
period in nanoseconds on every platform. On Windows it also starts each frame
at DWM's next vblank, which `DwmGetCompositionTimingInfo` gives, as Chromium
paces its software frames and winit #2412 proposes. When DWM has no timing, or
follows a monitor with another refresh rate than the window's, the plain
period is used.

`0004-windows-software-present-through-dxgi.patch` presents the software
renderer's frames through a two-buffer flip model swap chain, as Chromium's
software output does. Slint draws into a CPU-readable staging texture of a WARP
device, which needs no graphics driver. The damage is copied into the back
buffer, and `Present1` hands DWM the whole frame with its dirty rectangles. All
windows share one device. Where Direct3D 11 or DXGI isn't available, when the
first present fails, and when `SLINT_SOFTWARE_GDI` is set, softbuffer draws
with GDI as before. GDI no longer draws into a window once a flip model swap
chain presented to it, even after the swap chain is gone, so a present that
fails later gets a new swap chain instead. The swap chain's two buffers add two
window-sized surfaces, and the staging texture takes the place of softbuffer's
bitmap. The Windows packaging job runs `scripts/test-clean-exit.py` with both
presenters and prints the app's memory for each.

`0005-windows-fit-new-windows-into-the-work-area.patch` checks a window on
Windows before its first frame, after Slint gave it its preferred size. When
the window doesn't fit in the work area of the monitor that Windows put it on,
it moves inside and shrinks as far as needed. The patch sets the outer frame
itself, from the borders the window actually has, so the client area gets the
size Slint asked for. Flectar Mail's window keeps only the side and bottom
borders of the standard frame. A minimized window is left alone. Slint shows a
hidden window again where the user left it, unless it is on no monitor at all,
for example after the monitor it was on was disconnected. The Windows packaging
job's `scripts/test-clean-exit.py` fails when a window of the app doesn't fit
the work area of its monitor. The runners' screen is 1024 by 768 pixels.

`0006-keep-a-window-s-size-and-place-across-hiding.patch` records where a
window is before hiding destroys it. On Windows that is the window's placement,
with the rectangle it has when restored, which stays the one the user gave it
while the window is minimized or maximized, and the work area of its monitor.
The window created again on show gets that placement back before its first
frame instead of its preferred size. Patch 0005 then moves it only when that
work area changed while it was hidden, as after a resolution change, or when it
is on no monitor at all. Elsewhere the window is created at the size it had,
which `suspend()` saved, unless it was maximized or full screen, since that
size isn't the one it is restored to. A size or position the application sets
while the window is hidden wins. Flectar Mail maximizes the window again itself
(`src/window_controller.rs`).

`0007-windows-frame-a-size-set-before-showing.patch` keeps a size the
application sets while a window has no native window, and on Windows passes it
to patch 0005's check when the window is shown, as the preferred size is. The
frame is then set from the borders the window actually has, so the client area
gets that size. A window created maximized would be shown at once and remember
the frame winit made, so Flectar Mail maximizes its window only after showing
it (`src/window_places.rs`).

`0008-read-the-window-icon-only-where-it-is-shown.patch` leaves the `icon`
property unread on macOS, iOS, Android, the web and Wayland, where winit's
`set_window_icon` does nothing, so its image is never decoded there.

`0009-draw-an-svg-window-icon-at-full-size.patch` draws an SVG window icon at
256 pixels, or at 64 logical pixels where that is larger. The drawn pixels are
freed once winit has the icon. A raster icon keeps its own size.

`0010-windows-maximized-windows-across-scale-changes.patch` announces the size
of a maximized or full screen window again after a scale change on Windows, so
the window item gets that size at the new scale factor. Other windows keep
waiting for the resize winit makes after the change.

`0011-macos-software-present-through-iosurface.patch` presents the software
renderer's frames on macOS through IOSurfaces on a sublayer of the window's
view, placed as softbuffer places its own, as Chromium's software output does.
Slint draws into a buffer kept between frames, so only the damage is drawn. The
damage is copied into an IOSurface that the window server doesn't hold, with
the alpha that softbuffer also ignores set, and that surface becomes the
layer's contents. Each surface keeps what changed since it was last copied to.
A new surface is made only while the window server holds all the others, up to
three. At 120 Hz it holds two, so a window that keeps drawing has three: 66 MB
for a 3024 by 1898 pixel window. While the window server holds all three, the
frame waits for the next redraw rather than being drawn into a surface on
screen. A minimized or covered window frees its kept buffer and every surface
but the one on screen, and its next frame is drawn whole. The surfaces are
tagged sRGB, the colour space softbuffer's DeviceRGB images are shown in, so
colours stay the same on wide gamut screens. When an IOSurface can't be made or
locked, and when `SLINT_SOFTWARE_CGIMAGE` is set, softbuffer presents as before.

Measured on 12 December 2026 on a release build, on a 120 Hz MacBook with a
1512 by 949 point window at scale 2, scrolling the message list with pixel
wheel events for 12 seconds, two runs each. Frames per second are Slint's
`SLINT_DEBUG_PERFORMANCE=refresh_lazy,console` count of drawn frames, memory is
`footprint`'s physical footprint:

| | Frames per second | Idle | After scrolling | Peak |
| --- | ---: | ---: | ---: | ---: |
| CPU, IOSurface | 117 – 120 | 175 – 179 MB | 176 – 180 MB | 176 – 180 MB |
| CPU, softbuffer | 30 | 210 MB | 176 – 178 MB | 233 MB |
| GPU | 119 – 120 | 467 MB | 522 – 530 MB | 1269 – 1282 MB |

Softbuffer took about 33 ms a frame. The IOSurfaces don't raise the footprint,
since softbuffer's per-frame buffers and the window server's copies of them go.

`0012-macos-surrounding-text-for-the-input-method.patch` gives winit on macOS
the focused text input's text around the cursor, with the cursor and selection
(all of it since patch 0028), and turns `Ime::DeleteSurrounding` into an empty
composition commit whose replacement range covers those bytes and the
selection.

`0013-windows-software-frames-with-their-alpha.patch` adds the Cargo feature
`renderer-software-transparency`, which a build with the Windows-style look
turns on and no other. With it a window whose background isn't opaque as the
window is made presents its software frames through a swap chain made for
composition, with premultiplied alpha, and DirectComposition shows that swap
chain over the window. The background decides, as it does on macOS, because
every Slint window on Windows is made a transparent one and the window's
attributes can't. Qt's Direct3D backend and Chromium's software output
present this way, as does wgpu for Slint's GPU renderers. The presenter is
patch 0004's, with its staging texture, its damage and its pacing. It
presents a clear frame as it is made, so a swap chain that can't present is
found out while the window's own swap chain can still take its place. The
window counts on the alpha from then on, so a present that fails later gets a
new swap chain of the same kind.
`WinitWindowAccessor::presentation_may_use_transparency()` tells the
application whether a window presents this way. A window whose background is
opaque is presented as before, as is every window where DirectComposition
isn't available and when `SLINT_SOFTWARE_GDI` is set. Every line the patch
adds is behind the feature, so a build without it compiles the crate it
compiled before.

`0014-macos-the-app-s-own-menu-bar.patch` has the backend install its default
menu bar only where there is no main menu yet. The app makes its own in AppKit
(`src/menu_bar/`) before its first window, and the default one would take its
place as soon as a window became the active one. AppKit can also add hidden
Dictation and Emoji shortcuts each time a menu becomes the main menu
([Mozilla bug 1808223](https://bugzilla.mozilla.org/show_bug.cgi?id=1808223#c28)),
so the app sets its own only once.

`0015-macos-password-input.patch` keeps passwords out of Dictation. On macOS
winit ignores `ImePurpose::Password`, so the backend disables the input method
for passwords, withholds the text around the cursor and drops queued input
method events. This also turns off text composition in those fields. Show
password changes the input type to text, so `LineEdit` keeps correction and
completion off. The backend treats single-line text fields that opt out of
both as private.

`0016-windows-clipboard-line-ends.patch` turns each CRLF, and each CR on its
own, into an LF in text read from the Windows clipboard, and each line end
into a CRLF in text written to it. The macOS clipboard is left as it was.

`0017-draw-the-window-icon-once.patch` keeps the icon that a window's
attributes already hold when the window is made, unless the `icon` property
changed since it was drawn. A window made again after hiding starts from new
attributes, so its icon is drawn again.

`0018-blend-opaque-rows-byte-by-byte.patch` gives the window's pixel type its
own `blend_slice()`, which blends a row of opaque pixels as one row of bytes.
That is about 2.5 times as fast with the SSE2 instructions that every x86-64
processor has, and the pixels stay the same. A row with a translucent pixel, as
only a transparent window has, is blended as before.

`0019-macos-software-frames-with-their-alpha.patch` does on macOS what patch
0013 does on Windows, behind the same feature, which a build with the
Apple-style look turns on there. While a window's background isn't opaque, the
IOSurface presenter of patch 0011 copies the frame's own alpha, and the GPU
renderer's Metal layer composites with it as before. A framed window stays
opaque meanwhile. The background can turn clear and opaque again while the
window is up, as a sidebar folds away. Slint updates a window's properties
from a timer, after the frame that the change made necessary, so the patch
also looks at the background before each frame. Softbuffer ignores the alpha,
and `presentation_may_use_transparency()` says so where it presents.

`0020-macos-control-click.patch` makes a click with the left button a right
click on a Mac while Control is held, up to the release, as Qt and Chromium
do. AppKit reports it as the left button's, and winit leaves the rest to the
toolkit ([winit #4469](https://github.com/rust-windowing/winit/issues/4469)).

`0021-end-the-last-text-input-s-composition.patch` turns the input method off
and on again when another text field takes the focus, as Slint 1.19 did itself
before the core's `0018-keep-the-keyboard-between-text-inputs.patch`, and when a
field is pressed while the input method composes a word, as Slint 1.20 does
([Slint #15048](https://github.com/slint-ui/slint/pull/15048)). That closes the
accent menu of a held key and, on a Mac with winit's patch 0008
(`patches/winit/README.md`), ends the word, which the field has put into its
text already. On iOS patch 0046 takes its place.

`0023-run-change-handlers-before-waiting.patch` runs the handlers of changed
properties before the event loop waits. Slint runs them as the next iteration
begins, so a change that drew nothing new waited for another event. A question
that the window's close button should close stayed for three seconds on Linux,
or until the mouse moved over the window. Slint does this itself after a
callback of `invoke_from_event_loop()`
([Slint #14797](https://github.com/slint-ui/slint/pull/14797)).

`0024-type-the-accent-of-an-accent-key-and-space.patch` takes the text of the
space key when an accent key came before it. Slint turned the key into a space
by its name, so `'`, `"`, `^`, `~` and `` ` `` couldn't be typed on Wayland with
a layout that has them only this way. winit's code for Windows gives the key and
its text in the same form. A Mac keeps its own way, where Option and space type
a no-break space. The space key also types nothing now while a sequence of the
Compose key goes on, where Compose, space and `-` gave a space and `~`. winit
gives such a key no text, nor one that ends a sequence that doesn't exist. Other
keys type nothing then already. Slint's main branch still has both faults.

`0025-blink-the-text-cursor-as-set-in-kde.patch` also asks the settings portal
for KDE's `CursorBlinkRate`, a whole cycle in milliseconds, and leaves the
cursor still when it is 0, as KDE's platform theme does. Slint's main branch
asks only for GNOME's settings. KDE's portal doesn't announce a change of it, so
one counts from the next start of the application.

`0026-scroll-as-far-as-the-system-says.patch` turns a step of a mouse wheel into
lines of a third of 100 pixels, instead of 60 pixels a step. Windows says how
many lines or characters a step has, or that it is a page, and KDE's portal has
`WheelScrollLines`. Elsewhere on Linux it is three lines. winit reads the
setting on Windows as well from 0.31 on
([winit commit 317d62fb](https://github.com/rust-windowing/winit/commit/317d62fb)),
but gives a page as three lines. A Mac keeps its 60 pixels, because it sends
more lines the faster the wheel turns. A touchpad on Windows and X11 arrives in
parts of a step and goes as far as the wheel, as in GTK and Qt. The core's patch
0024 keeps a step in view.

`0027-macos-alpha-of-the-frame-drawn.patch` goes with patch 0019 and with the
software renderer's `0006-background-of-the-frame-drawn.patch`. The parts of the
window that a frame creates can change its background, so the IOSurface
presenter asks whether the frame keeps its alpha once it is drawn.

`0028-macos-give-the-input-method-the-whole-text.patch` replaces patch 0012's
excerpt of 4000 bytes with the whole text. macOS counts the cursor's place
[from the start of the text](https://developer.apple.com/documentation/appkit/nstextinputclient/selectedrange()),
and an input method that sees it stand still takes the next letter for a new
word. In a text above 4000 bytes the excerpt moved along with the cursor, and at
the end of the text it could stop one letter before it. Korean syllables fell
apart there. The limit is winit 0.31's, for Wayland, and macOS has none. With
1 MB of Korean text, copying and counting for one key take about 3 ms.

`0029-replace-text-in-one-edit.patch` gives the text field one edit where winit
gives `Ime::DeleteSurrounding` and then `Ime::Commit`. As two edits, bold
chosen right before a Korean word was gone after its first letter, because the
composer takes the style of the text before the cursor after a deletion, and
undo stopped at a text without the syllable. The deletion waits for the commit
in `surrounding_deletion.rs`. Any other event, or the end of the events at
hand, does it alone, as before. In the message each edit is one step of undo.
In the subject and the other line fields Slint takes two for any text that
replaces some, also typed over a selection, and that is unchanged. An input
method also puts a finished syllable in again, unchanged, before the key that
ends it, and that is no edit. The deletion isn't done once the field, its text
or its selection changed. On Wayland winit 0.30 doesn't pass deletions on. Its
tests are `tests/surrounding_deletion.rs`.

`0030-scroll-as-far-as-other-apps-with-a-touchpad.patch` is for a touchpad under
Wayland, which arrives in pixels and scrolled one to one. The content now goes
2.5 pixels for each, as in
[GTK 4](https://gitlab.gnome.org/GNOME/gtk/-/blob/main/gtk/gtkscrolledwindow.c).
On KDE it goes as far as in Qt and Kirigami, where ten pixels are a step of the
wheel with lines of 20 pixels, so 6 pixels with the usual three lines. The
core's patch 0032 has the glide that follows.

`0031-accessibility-tree-of-a-moving-window.patch` leaves at least 150 ms
between two updates of the tree. The first change after a pause is sent at once.
So are a change of focus, coming back to the window, and what changes in the
control with the focus, such as typed text and the cursor in it, also while the
window moves. Until a program asks for the tree, no change starts anything. The
same code runs on Windows, macOS, Linux and iOS. Slint #14852 moves this code
into `i-slint-core`, so with the first release that has it, 0031 has to be made
again there if Slint has no pace of its own by then.

`0032-new-accessibility-ids-for-new-parts.patch` takes over
[Slint #14852](https://github.com/slint-ui/slint/pull/14852), which no release
has yet. The number of a part that is gone, such as a row scrolled away, isn't
given to the next new one, so a screen reader that still holds the old row
doesn't reach another one.

`0033-tell-when-a-touchpad-scrolled.patch` gives the core's glide after a swipe
on a touchpad the times of the swipe, which winit's patch 0017 takes from
Wayland, and tells it whether to glide as on KDE. Only events with a time are
from a touchpad. The parts of a step that some compositors send for a wheel have
none and go one to one, as before.

`0034-no-raw-mouse-and-keyboard-reports.patch` tells winit that nobody reads raw
reports of the mouse and the keyboard. Slint only passes them on to a custom
application handler, which can still ask for them. They woke the application for
every move of the mouse while its window had the focus, on Windows too, and on
X11 also in the tray. winit's patch 0019 goes with it.

`0036-ios-follow-the-keyboards-layout-guide.patch` takes the place where the
on-screen keyboard rests from UIKit's
[layout guide](https://developer.apple.com/documentation/uikit/uikeyboardlayoutguide).
Apple
[recommends the guide](https://developer.apple.com/documentation/uikit/uiresponder/keyboardframeenduserinfokey)
over the frames that iOS tells of. UIKit lays out an unseen view by it. iPadOS
18 can put that view at its end at once, while the keyboard still slides there.
So a second view moves to the same place in the time and with the curve that iOS
tells, and its layer has what the keyboard covers in each frame on the way. On
iPadOS 17, and with iOS 26 on a phone held sideways, the guide can rest 3 or 4
points lower than the keyboard, and the second view is at its edge. As the
device turns, a page is laid out for the end of the turn at once, so the
keyboard is told to be at its end as well. The guide is only made for the first
text that is edited, because UIKit loads its whole keyboard for a view that has
one.

An iPad also tells of the keyboard of another app that shows beside this one,
but not always that it has gone. Slint leaves that keyboard out. Here it counts
only while a text is edited. After a change of apps iPadOS 26 can also tell of
this app's own keyboard when nothing in the window has it any more, and then
shows none. UIKit leaves the guide up in both cases. So a keyboard counts from
when iOS tells of it for a view of the window until iOS tells that it has gone.
While a text is edited this isn't asked, as iOS tells the same when the device
turns and the keyboard stays.

A window there can also be smaller than the screen and be moved. On iPadOS 27
the guide then stays as it was for the window's old place, even one that is made
after the move, until the window gets another size. So such a window goes by the
second view, and looks up its own place on the screen in each frame that it
draws. On iPadOS 18 the first place told after a move can be wrong, and the
right one follows.

A smaller window goes by the guide only as the device turns, while its size is
animated and until iOS tells where the keyboard is on the turned screen. Before
that iOS tells that the keyboard has gone. iOS 27 can also name the new place
while the screen itself has yet to turn, which is left out. iPadOS 26 names only
the window's own part of the keyboard there. iPadOS 27 can tell at the end that
the keyboard has gone although it still shows, and its guide says the same. The
window is then whole behind it, as with UIKit's own text fields.

Slint moves a view of its own between the two places that iOS names. For nearly
every keyboard that comes iOS 27 names an empty frame at the screen's origin as
the first one. For a moment the keyboard then seemed to cover the whole window,
and a page scrolled although its text field was in view. Slint's main branch
still does this. Here only the second place counts.

`0038-windows-frame-a-window-made-hidden.patch` gives the size that patch 0007 sets
to a window that the event loop made while the application kept it hidden, as at a
start into the tray, too. It came up taller by a title bar.

`0046-ios-text-input.patch` puts a view of its own over the text input with the
focus. It answers
[`UITextInput`](https://developer.apple.com/documentation/uikit/uitextinput)
with the text there, and passes on what UIKit changes as the composition or the
commit of an input method. It draws none of the text and lets every finger
through. The menu, the handles and the magnifying glass are iOS's own, as Apple
describes for
[a text view of one's own](https://developer.apple.com/documentation/uikit/adopting-system-selection-ui-in-custom-text-views).
When they show, and what a tap, a held finger and one near the cursor do, is as
it was measured at Apple's text fields on iOS 18.6, 26.5 and 27.2. The rules are
in `ios/text_input/touches.rs`. The menu waits until the text and the keyboard
rest, and for a text that the keyboard covers until the application has brought
that into sight. It goes with the keyboard, and so do the handles until that is
back. A finger counts from when it touched the screen, also in an application
that gets to it late (`patches/winit/0027-ios-when-a-finger-touched.patch`). The
glass only grows out of UIKit's own cursor and shrinks into that, so this is
there as well, unseen behind an empty mask. A finger
[near](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/WebProcess/WebPage/Cocoa/PositionInformationForWebPage.mm)
a word that is still being composed moves the cursor
[inside of that](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/WebProcess/WebPage/Cocoa/WebPageCocoa.mm),
as in WebKit, and a tap farther away only finishes the word. The keyboard does
that itself where one of Apple's text fields loses the cursor, as another view
takes over from it. So a text field takes over for a moment, which keeps the
keyboard on the screen. UIKit hears of a change before it is made. Otherwise the
keyboard puts a correction that it still holds back over what is selected by
then. A whole drag is one change to it, as the keyboard can take longer over
each than a finger does to its next movement. After a correction UIKit hears of
one more change, as iOS leaves the faded bubble of its suggestion over the word,
where no finger gets past it. The keyboard also ends the word that it finds the
cursor in with a space, so it comes to a text only once the cursor is where a
tap leaves it. Someone who puts the keyboard away, as with the key that an
iPad's has for that, takes the focus from the text input, as in
[WebKit](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/ios/WKContentViewInteraction.mm).
One for a password keeps it, as the search in iOS's list of passwords
[takes the keyboard](https://github.com/libsdl-org/SDL/pull/11845) as well, and
what is chosen there comes to the view of that text input. So does one whose
keyboard iOS itself takes, for an application beside this one on an iPad or as
an iPhone Duo is folded, and gives back to the same view. An application that
keeps the formatting of what is pasted gets Cut, Copy and Paste from the menu as
its keys for them, and the menu then has iOS's own Paste and Match Style as
well. An open pull request brings composed text to winit's own view, without a
menu, handles or a magnifying glass
([winit #4592](https://github.com/rust-windowing/winit/pull/4592)).

`0047-the-cursor-in-the-loupe.patch` keeps the cursor in sight while the
magnifying glass shows it, by the core's `0043-the-cursor-in-a-magnifier.patch`.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched manifest.

Slint 1.19 reaches the Wayland clipboard through smithay-clipboard on the event
loop's own connection
([Slint #14248](https://github.com/slint-ui/slint/pull/14248)), which Flectar
Mail carried as a backport for Slint 1.18 (Mail #108). smithay-clipboard is
pinned to 0.7.2, which uses SCTK 0.19 like winit 0.30. Version 0.7.3 moved to
SCTK 0.20 and would build a second copy.

The reader's rich-text copy and primary selection still go through arboard
(`src/reader_clipboard.rs`), which gives the copied text CRLF line ends on
Windows as patch 0016 does. Where arboard has no backend, rich copy falls back
to plain text through Slint.

## Verification and removal

```sh
python3 scripts/verify-slint-winit.py
cargo test --locked --test password_field
cargo test --locked --test windows_clipboard
cargo test --locked --test fades
cargo test --locked --test control_click
cargo test --locked --test accent_keys
cargo test --locked --test kde_settings
cargo test --locked --test wheel_step
cargo test --locked --test accesskit_pace
cargo test --locked --test ios_text_menu
cargo test --locked --test surrounding_deletion
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate, that
their lockfiles resolve it locally for Slint 1.19.1, and the smithay-clipboard
pin.

On macOS, run the app bundle with Dictation enabled. Switch repeatedly
between a search field in the main window and a separate composer. The main
menu should keep the same identity and the Edit menu's item count, including
hidden items, should stay constant. Check that the Dictation shortcut inserts
text at each cursor and that Cmd-X, Cmd-C, Cmd-V and Cmd-A still work.
Try the shortcut in a password field before and after choosing Show password.
Neither should insert text. Typing and paste should still work, and Dictation
should work again on returning to search.

When Flectar Mail moves to a Slint release on winit 0.31, the file drop patch
goes together with smithay-clipboard, as `patches/smithay-clipboard/README.md`
lists. The frame patches, the macOS one included, stay until a Slint release
paces and presents software frames the same way, and the window patches until
it places windows in the work area, keeps their size and place across hiding
and gives a size set before showing to the client area. The icon patches stay
until a Slint release leaves the icon alone where it is not shown, draws an SVG
icon at the size window switchers show and draws it once. The scale change patch stays until
a Slint release announces the size of a window that keeps its size in pixels
through a scale change.
Patches 0012 and 0028 go together with the patched winit, as
`patches/winit/README.md` lists. Patch 0013 stays until a Slint release
presents a transparent window's software frames with their alpha on Windows,
and patches 0019 and 0027 until one does on macOS and keeps a framed window
opaque.
Patch 0014 stays until a Slint release leaves a main menu alone that the
application made, or lets `BackendSelector` turn the default menu bar off.
Patch 0015 stays until the backend protects both masked and revealed passwords
on macOS. Its input method tests in `tests/password_field.rs` use the patched
module directly. Patch 0016 stays until a Slint release converts line ends on
the Windows clipboard, and its tests in `tests/windows_clipboard.rs` use the
patched module directly too. Patch 0018 goes with Slint 1.20, whose
`Argb8888Pixel` blends with SIMD instructions
([Slint #15034](https://github.com/slint-ui/slint/pull/15034)). Its test in
`tests/fades.rs` uses the patched module as well, and so does the test of
patch 0020, `tests/control_click.rs`. That patch stays until a Slint release
treats a Control-click as a right click. Patch 0021 goes with the core's 0018
at Slint 1.20. Patch 0023 stays until a Slint release runs these handlers before
it waits.
Patch 0024 stays until a Slint release takes the space key's text, and its test,
`tests/accent_keys.rs`, uses the patched module too. So does
`tests/kde_settings.rs` for patch 0025, which stays until a Slint release reads
KDE's setting. Patch 0026 stays until one reads both settings. With winit 0.31
the number of lines on Windows would count twice. Its tests are
`tests/wheel_step.rs` and one in `tests/kde_settings.rs`. Patch 0029 stays until
a Slint release replaces the text in one edit. Patch 0030 stays
until a Slint release scrolls as far as GTK and Qt with a touchpad. Its test is
in `tests/wheel_step.rs` too. Patch 0031 stays until a Slint release no longer
builds the tree in every frame. Its tests in `tests/accesskit_pace.rs` use the
patched module directly. Patch 0032 goes with the first Slint release that has
#14852. Of patch 0033 the times go once a release has
[slint#15678](https://github.com/slint-ui/slint/pull/15678) and its winit
backend passes them, and the kind of glide goes with the core's 0032.
Patch 0034 stays until a Slint release turns these reports off.
Patch 0036 stays until a Slint release follows the keyboard by its layout guide.
Patch 0038 goes with patch 0007.
Patches 0046 and 0047 stay until winit or Slint answers `UITextInput` and shows
iOS's menu and handles at a text. The tests of their rules,
`tests/ios_text_menu.rs`, use the patched module. Remove the vendored crate when
none is left.
