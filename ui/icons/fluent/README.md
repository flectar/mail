# Fluent icons

The Windows-style look draws its icons from Microsoft's
[Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons),
taken unchanged from the npm package `@fluentui/svg-icons` 1.1.348. They are
under the MIT License, kept in [LICENSE](LICENSE).

Each file has the name of the default look's icon it stands for, so
`outline/archive.svg` here is the Windows-style drawing of `Icons.archive`
and `filled/archive.svg` of `Icons.archive-filled`
(docs/design-system.md, Looks). The outlines are Fluent's Regular style and
the filled ones its Filled style. The first line of each file names the
Fluent file it is, and `sources.json` lists them all.

WinUI keeps the Filled style for what is selected or switched on, so an icon
that only decorates navigation or a command is Regular in this look, whatever
the default look draws there. Where the default look has both an outline and a
filled icon, the filled file is left out here and the role shows its outline:
`Icons.archive-filled` is `outline/archive.svg`. Where the default look has
only a filled icon, as with `filled/tag.svg`, `filled/stack.svg` and
`filled/sliders.svg`, the file here holds Fluent's Regular drawing. A filled
file that stays marks a state, such as a starred message, the rail's current
workspace or a kind of file.

The 16 px drawing is used where Fluent has one, since the app shows most
icons at 16 px, and the next size up where it has none.

The files in `rtl` show in a language that reads from right to left
(docs/design-system.md, Right to left). They are reflections of the files here,
which `scripts/check-looks.py --fix` writes. Only the list with numbers is a
drawing of Fluent's own, as a reflection would turn its numbers around.

## Adding an icon

When the default look gains an icon, add the Fluent drawing of the same thing
under the same file name, with its first line naming the source as the other
files do, and add it to `sources.json`. `scripts/check-looks.py` fails while
an outline is missing. A filled drawing may be left out: the role then shows
its outline.
