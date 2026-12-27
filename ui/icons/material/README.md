# Material icons

The Material-style look draws its icons from Google's
[Material Symbols](https://github.com/google/material-design-icons), taken
unchanged from that repository at commit
`10ecc14790612ca8fd164e3f4ffe9c16fc50d5b7`. They are under the Apache License
2.0, kept in [LICENSE](LICENSE).

Each file has the name of the default look's icon it stands for, so
`outline/archive.svg` here is the Material-style drawing of `Icons.archive`
and `filled/archive.svg` of `Icons.archive-filled`
(docs/design-system.md, Looks). All are the Outlined style at weight 400 and
24 px. The outlines are the plain drawing and the filled ones the same symbol
with fill 1. The first line of each file names the Material file it is, and
`sources.json` lists them all.

Material 3 keeps the filled symbol for what is selected or switched on, so an
icon that only decorates navigation or a command is the plain symbol in this
look, whatever the default look draws there. Where the default look has both
an outline and a filled icon, the filled file is left out here and the role
shows its outline: `Icons.archive-filled` is `outline/archive.svg`. Where the
default look has only a filled icon, as with `filled/draft.svg` and
`filled/sliders.svg`, the file here holds the plain symbol. A filled file that
stays marks a state, such as a starred message or the rail's current
destination, a kind of file, or the floating button's icon.

The files in `rtl` show in a language that reads from right to left
(docs/design-system.md, Right to left). They are reflections of the files here,
which `scripts/check-looks.py --fix` writes. Only the list with numbers is a
Material Symbol of its own, as a reflection would turn its numbers around.

## Adding an icon

When the default look gains an icon, add the Material Symbol of the same thing
under the same file name, with its first line naming the source as the other
files do, and add it to `sources.json`. `scripts/check-looks.py` fails while
an outline is missing. A filled drawing may be left out: the role then shows
its outline.
