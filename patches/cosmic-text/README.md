# cosmic-text patch

## Room below a paragraph

The composer lays out its text with cosmic-text. A `BufferLine` is one line of
the text, which may wrap into several layout lines, and the next one starts
right below the last of them. cosmic-text 0.19 has no way to leave room there.
The composer needs it to show the space below a paragraph that Enter ended,
which the sent HTML gives the paragraph as `margin-bottom:0.75em`. A line that
Shift+Enter started has no room above it.

`0001-paragraph-spacing-after.patch` adds `BufferLine::set_spacing_after` and
`LayoutRun::spacing_after`. The room counts in the buffer's height, in
scrolling to the cursor and in `Buffer::hit`, which places a click in that room
on the line above. Layout is unchanged, so setting it shapes nothing again.

## Sources and adaptation

`crates/cosmic-text` is the published 0.19.0 archive, revision
`c24886c2471e5606587c46090cd25dbbf209186b`, plus one patch. We keep
`Cargo.toml.orig` for provenance and use the application lockfiles in place of
the standalone lockfile. The test fonts and screenshots (`fonts/`,
`screenshots/`, 4.4 MB) are left out: only the crate's own tests read them. So
are its CI files (`.github/`) and its `.gitattributes`, which would mark the
test images here for Git LFS.

## Verification and removal

```sh
python3 scripts/verify-cosmic-text.py
```

Drop the patch when cosmic-text offers room after a line, and move the composer
to that API.
