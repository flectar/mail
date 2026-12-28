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
## Opaque pictures in a window

A picture without transparency goes into the window as it is, but its three
bytes a pixel become four on the way. x86-64 processors have an instruction for
that since SSSE3, which the compiler may not count on, so the row was copied a
byte at a time.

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
text already. On iOS it would put the keyboard away, so there the input method
stays on.

`0022-ios-forget-a-closed-keyboard.patch` reports no on-screen keyboard once it
has left the window. The backend follows the keyboard's frame and kept the last
one, below the screen, as its place. After the device was turned, that place
lay inside the window, and the interface kept clear of a keyboard that wasn't
there. Slint's main branch still does.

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
between two updates of the tree. Sent at once are a change of focus, coming back to the window, and what changes in the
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

`0048-tell-of-a-screen-reader.patch` tells the core whether a program reads the
window's accessibility tree, and when that starts and stops. The core's patch 0048
lays out the text of an input that shows nothing only then.

`0051-blend-rows-of-coverage-with-vector-instructions.patch` gives the window's
pixel type its own `blend_coverage_slice()`, which patch 0043 of
`patches/slint-renderer-software` calls for each row of a letter or an icon. It
blends four pixels at a time with SSE2 or NEON, which every x86-64 and 64-bit
Arm processor has, and the pixels are the same.

`0052-take-over-what-the-last-frame-drew.patch` draws with `render_after()`, patch
0047 of `patches/slint-renderer-software`, where softbuffer hands out the last
frame's pixels, which patch 0045 of `patches/softbuffer` adds. The compositor is
told only of what the frame changes.

`0053-macos-take-over-what-the-last-frame-drew.patch` does the same with the
surfaces of patch 0042, which got all they lacked before Slint drew over a part
of it.

`0034-no-raw-mouse-and-keyboard-reports.patch` tells winit that nobody reads raw
reports of the mouse and the keyboard. Slint only passes them on to a custom
application handler, which can still ask for them. They woke the application for
every move of the mouse while its window had the focus, on Windows too, and on
X11 also in the tray. winit's patch 0019 goes with it.

`0035-tell-the-filter-of-a-macs-frames.patch` lets the app's filter for window
events hear of the frames that a display link draws on a Mac. The link draws
them itself, as winit sends no redraw while a menu is open, and so the filter
only heard of the first ones. The app waits for a frame before it opens a mail,
and waited 50 ms each time instead. What the filter answers counts, as with
winit's own event, and one that is running already isn't called again.

`0038-windows-frame-a-window-made-hidden.patch` gives the size that patch 0007 sets
to a window that the event loop made while the application kept it hidden, as at a
start into the tray, too. It came up taller by a title bar.

`0057-ask-for-the-desktops-settings-early.patch` asks the settings portal on a
thread of its own as soon as the backend is made. Slint asks when the event loop
first turns, after the app has prepared its window, and then holds the window
back until the answers are there. With GTK's portal the window came 15 ms later
than without one. The answers now arrive while the app prepares, and the event
loop applies them on its first turn. The changes that follow, the 500 ms after
which the window shows without answers, and the settings themselves stay as they
were.

`0058-less-work-while-a-program-reads-the-window.patch` goes on from 0031. Of the
control with the focus only what it says is sent at once. Where it lies on the
screen waits its turn like every other change. Before, a control that moved with
the content had an update in every turn of the event loop, and each one moved the
content again, so the loop never slept while a message glided. The first change
after a pause now waits 30 ms, and an update waits for a frame that is still to
be drawn, both together never longer than 150 ms. A window that goes first
removes its nodes on Linux, because accesskit_unix otherwise keeps them on the
accessibility bus for good
([AccessKit #877](https://github.com/AccessKit/accesskit/issues/877)). Without
any such program, the loop no longer asks in every turn whether a window with a
running animation is minimized when its next frame is already on its way.

`0059-windows-make-the-device-beside-the-window.patch` makes the Direct3D device
that patch 0004 presents with on a thread of its own while Windows creates the
window, so a start waits for the longer of the two instead of for both. Nothing
is made before a window is, and with a device that another window already has no
thread starts. If the thread fails, the device is made after the window, as
before, with the same errors and the same way back to GDI.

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

`0040-copy-opaque-rows-with-vector-instructions.patch` gives the window's pixel
type its own copy of a row of RGB pixels, which patch 0040 of
`patches/slint-renderer-software` calls. It copies four pixels at a time where
the processor has SSSE3, which it asks for at run time, and one at a time
elsewhere. The pixels are the same.

`0041-give-back-spare-frames.patch` adds
`WinitWindowAccessor::release_spare_frames`, which Flectar Mail calls once its
windows rest. The software renderer passes it on to the patched softbuffer, which
gives back the second buffer of a window on Wayland. See
`patches/softbuffer/README.md`.

`0042-macos-one-surface-at-rest.patch` has the presenter of patch 0011 draw
straight into an IOSurface and keep no picture of its own beside them. A window
that had been drawing held four pictures of its size, 68 MB at 1320 by 800
points on a Retina screen, and at rest it needs the one on screen. Before Slint
draws the damage, the surface gets what changed since it was last drawn into,
copied from the one on screen. The surface on screen is never drawn into, even
while the window server doesn't hold it. While the other two are held, nothing
is drawn, so Slint keeps the damage for the next redraw.
`release_spare_frames` lets the system take the memory of the surfaces that
aren't on screen (`IOSurfaceSetPurgeable`). One the system emptied gets the
whole picture before it is drawn into again. Changing whether the frames keep
their alpha draws the window whole, as the surfaces only hold opaque pixels
until then. What a surface lacks is kept track of in
`renderer/sw/kept_surfaces.rs`, which has no macOS in it, so that its tests run
everywhere.

`0043-windows-no-staging-texture-at-rest.patch` has `release_spare_frames` free
the staging texture of patch 0004, one picture of the window's size, as the swap
chain holds what is shown. WARP keeps the memory of a freed texture for the next
one unless `IDXGIDevice3::Trim` is called too. The next frame makes a new one,
draws its damage into it and copies that into the back buffer. Slint covers what
it draws over, so it needs nothing of the frame before. Only a present of the
whole frame, as after a hidden window's, draws all of it again if the texture
doesn't hold it.

`0044-macos-no-picture-of-a-hidden-window.patch` frees the last surface of patch
0042 a second after the application hid the window, 17 MB at 1320 by 800 points
on a Retina screen, and takes it off the layer. A closed window whose app stays
in the menu bar kept it for as long as it was closed. Done at once, it left one
in 18 closing windows empty for a frame. A covered or minimized window keeps its
picture, which Mission Control and the Dock show. The frame before the window is
shown again is drawn whole, as the first one is.

`0045-present-a-shown-window-without-drawing.patch` presents the first picture
of a window on X11 again once the window is mapped, instead of drawing it a
second time. The X server discards what is presented before, but softbuffer keeps
the picture. It does the same for a window that was minimized or covered. Where
the buffer lost the picture, with another size or with the pages that patch 0041
gives back at rest, everything is drawn as before. So it is with a swap chain on
Windows and with IOSurfaces on macOS.

`0060-x11-draw-while-the-window-is-framed.patch` shows a new window on X11 before
its first picture is drawn. The window manager takes several milliseconds to put
its frame around a window, and Slint waited for that with the picture finished.
The picture isn't presented until the window is there, because the window
manager may give it another size. The window has its background color until then.
Needs winit's patch 0023.

`0061-x11-draw-the-window-icon-beside.patch` draws the icon of a new window on X11
on a thread of its own, which gives it to the window while the window manager
still puts its frame around it. It took 2 ms before the first picture. Needs the
core's patch 0074.

`0062-x11-draw-a-maximized-window-once.patch` draws the first picture of a window
that opens maximized on X11 in the size it probably gets, instead of the one it is
restored to. Where the window manager gives it another size, it is drawn again.
Needs patch 0025 of `patches/winit`.

`0063-windows-open-maximized.patch` does the same on Windows. winit shows a window
that is made maximized at once, before its first picture and before it has the
place it is restored to. The window is made without that state and keeps hidden
until its place is right and the first picture is drawn at the size it gets, the
work area less a caption if it has one. Then it shows maximized in one step. Needs patch 0026 of `patches/winit`.

`0065-wayland-maximize-after-the-first-picture.patch` maximizes a window that opens
maximized on Wayland right after its first picture. A compositor puts a window
where it belongs with that picture. Mutter 48 and KWin 6.3 give one that asks
earlier a place without knowing its size, so it is restored to a corner or partly
off the screen ([mutter#2608](https://gitlab.gnome.org/GNOME/mutter/-/issues/2608)).
Needs patch 0063.

`0066-when-a-press-was-made.patch` passes the time of a press to the core, which
counts a double click by it. Needs the core's patch 0076 and patch 0027 of
`patches/winit`.

`0054-ios-free-textures-when-leaving.patch` empties Skia's cache of textures as
the app leaves the screen on iOS, 5 to 14 MB with a message open. Slint empties
it when the app comes back, as work that iOS rejected in the background leaves
stale entries, and draws nothing in between.

`0056-hand-on-fewer-moves-of-the-mouse.patch` is ours. Slint keeps only the
newest move of the mouse, but handed it on each time before it waited, so a mouse
that reports 1000 positions a second sent nearly every one of them through the
window. The first move after a pause still goes at once, and the next ones at most
every 7 ms, a little less than the 8 ms between the reports of an ordinary mouse.
Any other event, a frame too, hands the newest one on first, as before.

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
cargo test --locked --test surrounding_deletion
cargo test --locked --test window_surfaces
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
at Slint 1.20. Patch 0022 stays until a Slint release forgets a closed
keyboard's place, and patch 0023 until one runs these handlers before it waits.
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
Patch 0034 stays until a Slint release turns these reports off, and patch 0035
until one tells the filter of these frames. Its test is
`tests/redraws_on_a_mac.rs`, which has to be run on a Mac.
Patch 0038 goes with patch 0007.
Patch 0040 goes with
patch 0040 of the software renderer, and its test is in `tests/fades.rs`.
Patch 0041 goes with the patched softbuffer and patch 0042. Patch 0042 goes with
patch 0011, and its test is `tests/window_surfaces.rs`. Patch 0043 goes with
patch 0004, and patch 0044 with patch 0042. Patch 0045 only saves
time, and its test is in `tests/window_buffers.rs`. Patch 0048 goes with the
core's 0048. Patches 0060 to 0063 only save time. The test of the first is in
`tests/window_buffers.rs` too. Patch 0065 stays until the Mutter and KWin of all
supported systems know the size.
Patch 0054 stays until a Slint release empties the cache when the
app leaves.
Patch 0057 stays until a Slint release asks before the event loop turns. Its
test, `tests/portal_settings.rs`, uses the patched module directly.
Patch 0056 only saves time, and its tests are in `tests/pointer_moves.rs`.
Patch 0058 goes with 0031, except the removed nodes, which stay until AccessKit
#877 is fixed, and the question whether a window is minimized, which stays until a
Slint release asks it last. Patch 0059 goes with 0004.
Patch 0066 goes with the core's 0076.
Remove the vendored crate when none is left.
