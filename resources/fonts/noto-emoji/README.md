# Noto Emoji

This directory contains the unmodified Noto Emoji variable TrueType font used
for the emoji that a system has no color font for, or that its font lacks.

- Family: `Noto Emoji`
- Upstream file: `NotoEmoji[wght].ttf`
- Source: <https://github.com/google/fonts/tree/main/ofl/notoemoji>
- SHA-256: `de6c18832938afc99caf132b39d6a30a19bac7f2e812e28db2535b4608d27551`

The font remains separate from Google Sans Flex. At startup, Flectar Mail
puts it after the system's emoji font in Fontique's generic emoji family, which
lets Slint and Parley select it only for emoji clusters in otherwise normal UI
text. On phones it is the only one there. It is also the last font asked for
characters that stay text, such as a plain heart, when no other font has them.
The outline font is used because it works with Slint's software renderer on
every target.

The font is distributed under the SIL Open Font License 1.1 in `OFL.txt`.
