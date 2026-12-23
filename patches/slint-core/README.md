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

## Sources and adaptation

`crates/i-slint-core` is the published 1.19.1 archive, revision
`5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus eleven patches. The tenth comes
from upstream and the others are ours.
`0001-keep-flings-with-reduced-motion.patch` lets a release fling as usual while
motion is reduced. What stays reduced is the decoration around it.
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

`0009-swipes-in-lists.patch` gives a `SwipeGestureHandler` the drags that go its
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
where it is instead of flinging. A second finger that lands ends a swipe as a
cancelled touch does. Slint's own cases pass as with 1.19, apart from
`input/swipegesturehandler`, which expects an inner handler to miss the moves of
those 100 ms.

`0010-cancelled-touches.patch` ends a touch that the system takes away with an
exit alone, so nothing counts it as a click or a finished swipe, and a press
that is still held back is dropped with it. This is
[Slint #14881](https://github.com/slint-ui/slint/pull/14881), merged upstream
after 1.19 was branched off, without its test case.

`0011-mouse-leaving-during-a-touch.patch` lets a finger go on when the mouse
pointer leaves the window. GNOME hides the pointer once a finger lands, and
winit reports that as leaving. Slint takes it for the end of the touch, so with
the patch before this one that tap would be lost.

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

When a Slint release keeps flings with reduced motion, scrolls a `Flickable` for
a drag near its edge, reports a reliable layer texture limit, places the
Android text menu of read-only text, shows an image the application draws at
the size it takes, lets the application choose its own motion preference, gives
a list's rows the swipes across them, ends a cancelled touch without a click and
keeps a touch when the mouse pointer leaves, remove the vendored crate, this
directory, the three manifest patches, the root workspace exclusion, the
`.gitattributes` entry, the verifier, its CI step, and its paragraph in
`THIRD_PARTY_NOTICES.md`.
Then update the three lockfiles and `packaging/flatpak/cargo-sources.json`.
