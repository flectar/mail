# Mail provider artwork

The account chooser loads these SVGs from the app bundle. Opening the
chooser makes no network request for artwork.

## Sources and versions

The six files below matched the linked SVGs byte for byte on 19 December
2026. The first 12 hexadecimal digits of each file's SHA-256 identify the
version bundled here. Verify a replacement with `sha256sum` and update its
entry when changing an icon.

- `82423276389b` The [Exchange icon](https://commons.wikimedia.org/wiki/File:Microsoft_Exchange_(2019-present).svg) is the Microsoft Office team's [SVG](https://upload.wikimedia.org/wikipedia/commons/e/ea/Microsoft_Exchange_%282019-present%29.svg) from the 16 January 2020 revision on Wikimedia Commons. It identifies Exchange Online on the Microsoft 365 sign-in button.
- `5843ac656fdd` [Fastmail](https://www.fastmail.com/) publishes [its mark](https://www.fastmail.com/favicon.svg).
- `b041317f5540` [Stalwart](https://stalw.art/) publishes [its mark](https://stalw.art/favicon.svg).
- `025e05c1f4c5` [Zoho Mail](https://www.zoho.com/mail/) publishes [its product icon](https://www.zohowebstatic.com/sites/zweb/images/producticon/mail.svg).
- `e45b2c9032b5` [Yandex Mail](https://mail.yandex.com/) supplies the [mail service icon](https://yastatic.net/s3/passport-static/pwl-yandex/_/vite/assets/bYVTqeYM.svg) on its sign-in page.
- `982255f767a5` [Proton Mail](https://proton.me/) supplies the [transparent mail icon](https://pmecdn.protonweb.com/image-transformation/?s=c&image=image/upload/v1776940263/static/logos/mail/mail-icon.svg). Its background follows the chooser's theme. Only desktop clients can use [Proton Mail Bridge](https://proton.me/support/imap-smtp-and-pop3-setup).
- `13ba2624dd65` `google-translate-color.png` (`png/color-regular@2x.png`) and `1fdfd41d1528` `google-translate-white.png` (`png/white-regular@2x.png`) come unmodified from Google's [Cloud Translation attribution badges](https://docs.cloud.google.com/static/translate/images/google-translate-attribution.zip) per the [Cloud Translation Attribution Requirements](https://cloud.google.com/translate/attribution).

## Rights and notices

Wikimedia Commons classifies the Exchange artwork as public domain on
grounds of simple geometry. [Microsoft's brand guidelines](https://www.microsoft.com/en-us/legal/intellectualproperty/trademarks)
separately require permission for its product icons.

The other five sources provide no open-source license with the SVG. Each
provider retains its rights to its marks. See [Zoho's usage guidelines](https://www.zoho.com/trademark-usage-guidelines.html)
and the [attribution in the third-party notices](../../../THIRD_PARTY_NOTICES.md#mail-providers).
Inclusion in this repository grants no additional rights to the marks.

The chooser lists iCloud Mail by name. [Apple’s guidelines](https://www.apple.com/legal/intellectual-property/guidelinesfor3rdparties.html) restrict use of its marks.

The Google Translate attribution badges are governed by the [Cloud Translation Attribution Requirements](https://cloud.google.com/translate/attribution) and Google's [Brand Features guidelines](https://www.google.com/permissions/guidelines.html).
