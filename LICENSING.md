# Flectar Mail licensing

Flectar Mail is one open-source application. There is currently no separate
“community edition”, “commercial edition”, or proprietary Flectar Mail client.

## Open-source application

Unless a file or directory says otherwise, the Flectar-authored source code in
this repository is licensed under the GNU Affero General Public License,
version 3 only (`AGPL-3.0-only`). The complete terms are in [`LICENSE`](LICENSE).

The AGPL permits use, study, modification, redistribution, and commercial use.
When its conditions apply, distributors must provide corresponding source under
the same license. Modified versions offered for remote interaction must also
offer their corresponding source to those users.

Every client feature published in this repository, including integrations with
optional hosted services, remains under its stated open-source license.
Publishing a version under the AGPL is permanent: later business or licensing
decisions cannot revoke the rights already granted for that version.

## Additional permissions

Apple's App Store and TestFlight deliver every app under Apple's own terms,
which restrict what people may do with their copy more than the AGPL allows.
The iPhone and iPad app also uses Slint under a license that isn't compatible
with the AGPL. So that the app can be offered there, its copyright holders give
these two additional permissions under section 7 of the AGPL:

> **Apple's App Store and TestFlight.** If you convey the Program, or any
> covered work, in object code form through Apple's App Store or TestFlight,
> the licensors of the Program grant you additional permission to convey it
> under the terms Apple applies or requires for the apps those services
> deliver, such as the Usage Rules and the Licensed Application End User
> License Agreement in the Apple Media Services Terms and Conditions, the
> TestFlight Terms of Service, and Apple's code signing and digital rights
> management, even where those terms restrict recipients more than this
> License allows. This permission covers those terms only. You must comply
> with this License in every other respect, including by making the
> Corresponding Source available as section 6 requires, and anyone who
> receives the work in another way keeps every right this License gives them.
>
> **Slint.** If you modify the Program, or any covered work, by linking or
> combining it with Slint (or a modified version of that library), containing
> parts covered by the terms of the Slint Royalty-free Desktop, Mobile, and Web
> Applications License, the licensors of the Program grant you additional
> permission to convey the resulting work. Corresponding Source for a
> non-source form of such a combination shall include the source code for the
> parts of Slint used as well as that of the covered work.

They apply to the code under `AGPL-3.0-only` in this repository whose
copyright holders have given them. Flectar gives them for the code it holds the
copyright to, and contributions come with them, as
[Contributions](#contributions) says. Contributions made before these
permissions were added carry them only once their authors agree. Until then,
builds offered through the App Store or TestFlight leave that code out, and so
must anyone else who uses these permissions. Anyone who conveys Flectar Mail
may remove these permissions from their copy, as section 7 of the AGPL allows.

Everything else the AGPL asks still applies to those builds. Their source is
this repository, the store listing says where to find it, and the same app is
also published here without Apple's terms. Offering the app through Apple also
means meeting the Slint Royalty-free license, including its attribution.

## Optional paid services

Flectar may fund development by operating optional paid services that require
ongoing infrastructure, such as hosted encrypted synchronization, relays,
storage, managed processing, or support. A subscription purchases access to
that service; it does not purchase a differently licensed Flectar Mail client.

The software and operational configuration used to run a Flectar-hosted
service may be developed separately and may not be included in this repository.
Merely communicating with an independent service over a network does not place
that service in this repository or change the service's license. If a service
does copy, modify, or derive from AGPL-covered code, the AGPL continues to apply
according to its terms, including its network-source requirements.

No paid Flectar service or entitlement described here exists merely because it
is mentioned as a possible business model. Any actual offering will have its
own published scope, price, privacy terms, and service terms before launch.

## Contributions

Outside contributions are accepted under the license that applies to the files
being changed, usually `AGPL-3.0-only`. A contribution to files under the AGPL
also comes with the [additional permissions](#additional-permissions) above.
Contributors retain copyright and must have the right to submit their work under
those terms. See
[`CONTRIBUTING.md`](CONTRIBUTING.md) for the contribution process.

## Trademarks

The software license does not grant rights to the Flectar name, the Flectar
Mail name, logos, application identifiers, or other brand assets. Forks remain
welcome under the AGPL, but distributed modified versions must follow
[`TRADEMARKS.md`](TRADEMARKS.md), including the renaming requirements.

## Third-party material

Dependencies, vendored components, fonts, and example brand marks retain their
own licenses and notices. They are documented in
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and the `LICENSES/`
directory. Flectar cannot offer commercial rights to material it does not own.

## Practical summary

| Use | Flectar Mail |
|---|---|
| Use privately or commercially | Yes |
| Modify or fork | Yes |
| Sell copies or services | Yes |
| Distribute a closed-source modified build | No |
| Distribute through Apple's App Store or TestFlight | Yes, under the additional permissions, with the source, and with Slint's attribution |
| Use Flectar branding for a modified distribution | No |
| Use an optional Flectar-hosted service | Subject to that service's terms |

This document explains the project's licensing model; the applicable license
texts control if there is any conflict.
