# Google Sans Flex

This directory contains the Google Sans Flex variable TrueType font used for
Flectar Mail's application UI and compose editor, with the axes they use.

- Family: `Google Sans Flex`
- Upstream file: `GoogleSansFlex-VariableFont_GRAD,ROND,opsz,slnt,wdth,wght.ttf`
- Source: <https://fonts.google.com/specimen/Google+Sans+Flex>
- Retrieved: 2026-08-25 from the official Google Fonts asset host
- Upstream SHA-256: `c6d53424121196b81de816b8daccf200e285dd506df43766db3d7e8cdf06ee30`
- SHA-256 of this file: `8e035ecf0ebae98ad4d8bf12827714e5d9be9ae3b01eca4c270ccc5ea9cd9651`
- License: SIL Open Font License 1.1; see [OFL.txt](OFL.txt)

The upstream font also varies in optical size, grade, and roundness. Those axes
are fixed at their defaults here, so letters look the same, and the data for
them, which laying out and drawing text would go through, is left out.
Reproduce with FontTools:

```sh
python3 scripts/make-interface-font.py UPSTREAM.ttf
```

Slint and cosmic-text continue to use platform fonts when a required glyph is
unavailable in this family.

Received email HTML is intentionally excluded. Its typography remains
sender-controlled, with the renderer's independent email fallback stack.
