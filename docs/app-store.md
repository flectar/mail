# App Store

Flectar Mail for iPhone and iPad goes to the App Store, and its prereleases to
TestFlight. Apple signs the copies it installs. The rules every build meets
for the App Store, such as the purchases its copies leave out, are in
[platform/ios/README.md](../platform/ios/README.md#app-store-requirements).

## Before the first submission

1. In Certificates, Identifiers & Profiles, register the explicit App ID
   `com.flectar.mail`. It needs no capabilities: background app refresh and
   local notifications come with every App ID.
2. In App Store Connect, choose **Apps > New App**: platform iOS, name
   **Flectar Mail**, primary language English (U.S.), bundle ID
   `com.flectar.mail` and SKU `flectar-mail`.
3. Under **Business**, give the trader details the Digital Services Act asks
   for, without which the App Store doesn't offer an app in the European Union.
   The App Store shows them on the app's page there.
4. Add the iOS platform to the Microsoft registration the iOS build carries,
   as the [iOS README](../platform/ios/README.md#accounts-and-sign-in)
   describes, so **Continue with Outlook** works on iPhone and iPad.
5. The app is free and sells nothing in the app, so it needs no Paid Apps
   Agreement, banking or tax forms.

## Versions

The App Store takes releases only, since betas belong on TestFlight (App
Review Guideline 2.2), so upload each prerelease to TestFlight and submit
releases for review. The version number takes only numbers, so a version's
prereleases share it and differ in their build numbers, which follow the
Android version codes: `0.1.0-beta.2` is version 0.1.0, build 1001002, and
`0.1.0` itself is build 1009999. Once a version is out on the App Store, App
Store Connect takes no more builds of it, TestFlight's included.

## App information

These are set once, for every version.

**Name** and **Subtitle:** `fastlane/metadata/ios/en-US/name.txt` and
`subtitle.txt`.

**Category:** Productivity.

**Content rights:** the app shows third-party content, the mail people
receive, and has the rights it needs to show it.

**Age rating:** Messaging and Chat and User-Generated Content apply, since
people exchange email, and the app has the reporting and blocking Guideline
1.2 asks of such apps: **Move to spam** and **Block sender**. Unrestricted Web
Access doesn't, because links open in the browser. Answer no to the rest,
Parental Controls, Age Assurance, Shared Location and Dating and Relationships
included. The app then comes out at 4+, as other email apps do, and at A12 in
Brazil, which rates messaging higher.

**Privacy Policy URL:** <https://flectar.com/mail/privacy/>

**App Privacy:** only Flectar Mail Sync sends Flectar data, and only for those
who turn it on. Answer that the app collects **Identifiers > User ID** (the
Sync group's ID) and **Identifiers > Device ID** (each device's ID in the
group), linked to the person because a subscription records its group, used
for App Functionality, and not for tracking. Everything else a person syncs is
end-to-end encrypted, so Flectar can't read it. Mail goes to the person's own
mail servers, and to translation or AI services only if they set them up.

**Export compliance:** `Info.plist` answers it for every build
([platform/ios/README.md](../platform/ios/README.md#app-store-requirements)).

**Pricing and Availability:** make the app free, and leave out France until
Apple has the French encryption declaration, and China mainland, which needs
an ICP filing. Clear the availability on Macs with Apple silicon and on Apple
Vision Pro, which App Store Connect turns on by default: the Mac has its own
build, and the iPhone and iPad app wasn't made or tested for either.

## The version page

**Screenshots:** `fastlane/metadata/ios/en-US/screenshots`. Upload each folder
to its display, in file name order: `iphone-6.9` to the iPhone 6.9" display,
`iphone-6.3` to the 6.3" one, and `ipad-13` to the iPad 13" display.

**Promotional Text, Description and Keywords:** the files of the same names in
`fastlane/metadata/ios/en-US`.

**Support URL:** <https://flectar.com/contact/>, which gives an email address
and phone number, as Apple asks.

**Marketing URL:** <https://flectar.com/mail/>

**Copyright:** 2026 Flectar

**Version Release:** release it manually, so the App Store has the version
when its GitHub release is out.

**App Review Information:** sign-in is required. Give the review mailbox's
address and password, the one the other stores' reviewers use, and check
shortly before each submission that it still signs in over IMAP and sends over
SMTP. Add these notes:

> Flectar Mail is a free, open-source email, calendar and contacts app. It has
> no account of its own: people add the mail accounts they already have.
>
> To sign in, tap Connect another provider on the welcome screen, choose IMAP,
> and enter the demo account from Sign-in Information. Its server for both
> IMAP and SMTP is mail.flectar.com, with IMAP on port 993 and SMTP on port
> 465, both over TLS. The mailbox holds sample mail and can send.
>
> Continue with Outlook signs in with a Microsoft account. Continue with Gmail
> needs a Google app registration of the person's own for now, so it is off,
> and the welcome screen explains how to add Gmail with an app password
> instead.
>
> Flectar Mail Sync is an optional paid web service: it stores a person's
> mail setup and scheduled emails end-to-end encrypted in the cloud, so all
> their devices stay the same. The mail app is free and works fully without
> it. Following Guideline 3.1.3(f), the app is a free, stand-alone companion
> to that web service. Copies installed from the App Store offer no way to
> buy it and don't say where it is sold. Anyone can start a free trial under
> Settings > Sync, and when it ends the app only says so.
> Someone who subscribed on the web joins this device there with a code, a QR
> code or their recovery code, and can delete Sync for every device there
> with Delete.

## TestFlight

TestFlight's **Test Information** needs a beta app description, which can be
the promotional text, a feedback email such as hello@flectar.com, the privacy
policy URL, and the same review account and notes. The first build of each
version goes to Beta App Review before external testers and a public link can
have it.

## Screenshots

`scripts/generate-store-assets.sh` renders the screenshots with the Google
Play ones, from the same invented inbox. Each is the whole screen as iOS shows
it: the app's ground reaches the screen's edges, with the status bar and home
indicator over it, at the size of an iPhone 17 Pro Max, an iPhone 17 Pro and a
13" iPad Pro in landscape. `scripts/check-store-listing.py` checks them and the
text against App Store Connect's limits.
