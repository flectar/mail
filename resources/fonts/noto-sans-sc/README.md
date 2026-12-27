# Noto Sans SC

This directory contains the unmodified Noto Sans SC Regular OpenType font,
which draws Chinese text in the iPhone and iPad app.

- Family: `Noto Sans SC`
- Upstream file: `Sans/SubsetOTF/SC/NotoSansSC-Regular.otf`, tag `Sans2.004`
- Source: <https://github.com/notofonts/noto-cjk/tree/Sans2.004/Sans/SubsetOTF/SC>
- SHA-256: `faa6c9df652116dde789d351359f3d7e5d2285a2b2a1f04a2d7244df706d5ea9`

iOS's own Chinese font stores its outlines in a format the app can't read.
Flectar Mail falls back to this font for Simplified and Traditional Chinese
when the system offers no other. `platform/ios/project.yml` copies the file
into the app, and the packages for other systems don't include it.

Copyright 2014-2021 Adobe (<http://www.adobe.com/>). Noto is a trademark of
Google Inc. The font is distributed under the SIL Open Font License 1.1 in
`OFL.txt`.
