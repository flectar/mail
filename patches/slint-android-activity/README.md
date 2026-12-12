# Android backend patch

Since Slint 1.18 the Android backend sends Back as a `Key.Back` key and
finishes the activity when no element takes it. Flectar Mail steps back through
its screens from the window's close request, which is how Back reached it
before, and a key needs an element with focus, which a phone often lacks after
a tap.

## Sources and adaptation

`crates/i-slint-backend-android-activity` is the published 1.19.1 archive,
revision `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus one patch, which is
ours. `0001-back-as-close-request.patch` sends a Back that no element takes to
the app as a close request, on Android 14 and later through
`OnBackInvokedCallback` and before that as `KEYCODE_BACK`, and the activity
finishes only when the app lets the window close.

Slint 1.19.0 stopped with `todo!()` when Android reported a pointer scroll,
which a mouse wheel or a touchpad sends
([Slint #14494](https://github.com/slint-ui/slint/issues/14494)). Slint 1.19.1
turns it into a scroll event, so the backport of
[Slint #14495](https://github.com/slint-ui/slint/pull/14495) that this
directory carried for 1.19.0 is gone.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the Android lockfile resolves the patched crate. Only the Android
app links this backend, so only `platform/android/Cargo.toml` patches it.

## Verification and removal

```sh
python3 scripts/verify-slint-android-activity.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patch, and compares every file with the vendored crate. It also
checks the Android manifest patch and that the Android lockfile resolves the
local crate for Slint 1.19.1.

When Flectar Mail takes Back as a key itself, remove the vendored crate, this
directory, the manifest patch, the root workspace exclusion, the `.gitignore`
and `.gitattributes` entries, the verifier, its CI step, and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the Android lockfile.
