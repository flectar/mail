# Buffers of windows drawn by the CPU

On Wayland, softbuffer draws frames into two buffers of the window's size in
turns. Compositors that make a texture of a buffer are done with it at once, as
GNOME, Hyprland, Weston and wlroots with OpenGL are, but the next frame still
goes into the other buffer and draws the changes of two frames. KWin and COSMIC
hold a buffer for as long as it is shown and need the second one, though not
while nothing is drawn. At 4K each of the two takes 32 MB, and a window that
was once that large keeps them when it gets small again.

## Sources and adaptation

`crates/softbuffer` is the published 0.4.8 archive, revision
`d871852faa1137d4615b99b9ad31c3ba80f345b5`, plus five patches, which are ours.

`0040-wayland-one-buffer-at-rest.patch` has one rule for all compositors, and
nothing in it asks which one is running:

- A frame goes into the buffer that is shown if the compositor has released it,
  so it only draws its own changes. The releases that have arrived are read
  first. If neither buffer is released, the first release decides.
- Otherwise it goes into the other buffer. If that one is empty or older than
  the last two frames, it first becomes a copy of the one shown, if both have
  the same size.
- `Surface::release_spare_memory` gives back the pages of the buffer that isn't
  shown and those past the end of the picture that is. It punches a hole in
  their files, which keep their size, so a compositor that maps them reads
  zeros there and gets no error. Flectar Mail calls it once the window rests.
- A buffer that gets another size counts as empty. Before, it kept its age,
  though its rows no longer matched.

`0041-x11-no-list-of-collected-replies.patch` stops a list that grew by 8 bytes
with every frame on X11 until the window was closed, about 1.7 MB for an hour of
drawing at 60 frames a second. After each frame softbuffer asks the X server for
a small reply, to learn when it has read the picture, and collects it before the
next one. It dropped x11rb's cookie for that reply all the same, and x11rb then
keeps its number in a list that only reading events through the same connection
empties, which nobody does.

`0042-dependency-scanner.patch` lists eight dependencies that `cargo machete`
can't see used: `wayland-backend` and `wayland-sys`, which only the features
name, and six for tests and examples that the published archive leaves out.

`0043-x11-no-buffer-at-rest.patch` has `Surface::release_spare_memory` give back
the whole buffer on X11, once the X server says that it has read the last frame.
The server has a copy of its own, so nothing changes on screen. The next frame
finds zeros in the buffer and presents only what it drew. Slint covers all it
draws over first, so it never reads what was there. Without shared memory the
buffer stays.

`0044-x11-pages-back-after-the-first-frame.patch` has the first frame after that
ask for all pages of the picture again, once it is on its way to the X server.
That frame is a small one as a rule, such as what a pointer that starts to move
changes. A click that follows draws much of the window, and would otherwise wait
for each page it draws on.

The copy asks for pages 256 KB at a time (`MADV_POPULATE_WRITE`, Linux 5.14) and
fills them right away, and from 10 MB on a second thread takes half of it.

The software renderer has to know the changes across both buffers, which patch
0041 in `patches/slint-renderer-software` adds. The call goes through
`WinitWindowAccessor::release_spare_frames`, patch 0041 in
`patches/slint-winit`.

`0045-wayland-read-the-last-frame.patch` adds `Buffer::pixels_and_last_frame()`.
A compositor that keeps the buffer it shows, as KWin and COSMIC do, leaves the
window the other one, which lacks what the last frame changed. Copying that is
faster than drawing it again, so the pixels of the buffer on screen can be read
beside those to draw into, while both have the same size and the older one holds
the frame before.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched crate.

## Verification and removal

```sh
python3 scripts/verify-softbuffer.py
cargo test --locked --test window_buffers
cargo test --locked --test x11_frames
```

The verifier downloads the checksum-pinned archive, checks its revision, applies
the patches, and compares every file with the vendored crate. It also checks that
the root, Android and OHOS workspaces patch the crate and that their lockfiles
resolve it locally. The test copies and gives back pages and compares frames
drawn into either buffer with whole ones. The other draws thousands of frames
on an Xvfb of its own, resizes and drops surfaces, and checks that no memory is
kept, that a window shows the same when its buffer is given back between
frames, and that the first of them brings the buffer back.

Patch 0041 goes once a softbuffer release keeps the cookie from being dropped.
When a release also draws into a released front buffer and can give back
the other one, remove the vendored crate and this directory, the manifest
patches in the three workspaces, the `.gitignore` and `.gitattributes` entries,
the notice in `THIRD_PARTY_NOTICES.md`, the verifier and its CI step, and move
`release_spare_memory` in `crates/i-slint-backend-winit/renderer/sw.rs` to its
call. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`.
