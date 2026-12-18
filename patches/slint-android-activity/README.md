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

## Sources and adaptation

`crates/i-slint-backend-android-activity` is the published 1.19.1 archive,
revision `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus three patches,
which are ours. `0001-back-as-close-request.patch` sends a Back that no
element takes to the app as a close request, whether it comes as
`KEYCODE_BACK` or through `OnBackInvokedCallback`, and the activity finishes
only when the app lets the window close.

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

## Verification and removal

```sh
python3 scripts/verify-slint-android-activity.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks the Android manifest patch and that the Android lockfile resolves the
local crate for Slint 1.19.1.

Drop `0002-read-only-text-menu.patch` together with the core's
`0006-read-only-selection-updates.patch` when a Slint release places the text
menu of read-only text. Drop `0003-held-touch-outside-popup.patch` when a Slint
release leaves a popup open for a touch that Android cancels. When no patch is left, because Flectar Mail also takes
Back as a key itself, remove the vendored crate, this directory, the manifest
patch, the root workspace exclusion, the `.gitignore` and `.gitattributes`
entries, the verifier, its CI step, and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the Android lockfile. The
`android:enableOnBackInvokedCallback` attribute in `AndroidManifest.xml` stays
until a Slint release takes one Back press once on Android 16.
