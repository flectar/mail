# iOS platform

`platform/ios` hosts the iOS app: the [XcodeGen](https://github.com/yonaskolb/XcodeGen)
project, the Objective-C bridges that `build.rs` compiles into the Rust
binary, and the Xcode build phase that runs Cargo. `src/platform/ios.rs` is
the application side of the host contract in
[platform/README.md](../README.md).

Releases include an unsigned IPA that people sideload with their own Apple ID;
[docs/install.md](../../docs/install.md#ios) explains how.

## Building

On a Mac with Xcode 26 or later, as App Store Connect requires:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
brew install xcodegen
cd platform/ios
xcodegen generate
open FlectarMail.xcodeproj
```

Choose a simulator, or your team under **Signing & Capabilities** to run on a
device. The **Build Rust application** phase builds `flectar-mail` with Cargo
for each architecture Xcode asks for and embeds PDFium as a framework.

`scripts/package-ios.sh target/ios` builds what releases publish: an unsigned
archive packaged as `target/ios/flectar-mail-ios-arm64.ipa`, stamped with the
`Cargo.toml` version. `CFBundleShortVersionString` takes only numbers, so
prereleases share it, and `CFBundleVersion` follows the Android version
sequence (`0.1.0-beta.1` is build `1001001`), which AltStore and SideStore
compare to offer updates. It also packages the archive itself,
`flectar-mail-ios-archive.zip`, which a separate job signs for the App Store
and uploads to TestFlight without building again
([iOS App Store and TestFlight](../../docs/ios-app-store.md)). That archive
is unsigned and declares no entitlements, and the signed app gets them from
the App Store profile, so adding a capability (push notifications, App Groups,
associated domains and the like) needs the signing path checked again.

Each build writes a dSYM with the names of the app's functions and then
strips the binary (`scripts/split-ios-symbols.sh`), so a crash report shows
which functions ran but no files or lines. `rustfilt` makes the names
readable. On a Mac with memory to spare,
`CARGO_PROFILE_RELEASE_DEBUG=line-tables-only` adds files, lines and inlined
functions. GitHub's Macs would take hours longer for them, and a job there is
stopped at 6 hours.

## The Apple-style look

The app carries its Apple-style look as `FlectarMailLook.framework`: the app
built again with the `look-apple` feature, which the program loads when
**Look** in Settings chose it
([docs/design-system.md](../../docs/design-system.md#the-systems-look-in-the-downloads)).
`scripts/build-ios-look.sh target/ios-look` builds the framework with its
dSYM, and `scripts/package-ios.sh target/ios --look target/ios-look` puts it
into the app and checks it against the app. Each of the two builds takes
hours on GitHub's Macs, so a release runs them as two jobs at once and
packages in a third: `package-ios.sh --archive-only` stops at the archive,
and `--archive` packages one that is built already.

To try the look in a simulator, run the app there from Xcode once, then build
the look for the simulator and copy it into that app:

```sh
scripts/build-ios-look.sh target/ios-look --simulator
cp -R target/ios-look/FlectarMailLook.framework path/to/FlectarMail.app/Frameworks/
```

The program and the framework are one process, and the Objective-C runtime
keeps one class under a name. `build.rs` therefore gives every class that a
bridge in this folder defines a name of its own in the look's build, so a new
class here needs nothing more. A category has no name to change, and neither
has a class that a dependency compiles in, so
`scripts/ios-look-framework.py` fails the packaging when either binary
defines a class from outside this folder.

A start in the look that doesn't finish goes back to Flectar Mail's own look
at the next launch
([docs/design-system.md](../../docs/design-system.md#the-systems-look-in-the-downloads)).
iOS also starts the app in the background, for a check for mail. Such a
start builds the look's window as any start does, and is guarded while it
does. Nothing of the look is drawn after that, so the guard goes as the app
hands its start to the event loop, and is back the first time the app comes
to the front (`flectar_app_in_background` in `BackgroundChecks.m`).

iOS may start the app ahead of its use as well, which Apple calls prewarming
([About the app launch sequence](https://developer.apple.com/documentation/uikit/about-the-app-launch-sequence)).
That page says today that none of the app's code runs in a prewarmed process,
and said for iOS 15 that the start runs up to the call of
`UIApplicationMain`, where the process waits until the app is opened or iOS
ends it. Both are covered: the app keeps no guard while it hands its start to
the event loop (`entering_event_loop` in `src/system_look.rs`), so a process
that iOS ends there is no start that failed, and the guard is back on the
loop's first turn.

## Text input

What is typed reaches Slint's text fields through a view that answers UIKit's
[`UITextInput`](https://developer.apple.com/documentation/uikit/uitextinput)
for the field with the cursor. winit's own view only takes single characters,
which leaves out every keyboard that composes them, corrections and dictation.
The view lies over the field, draws none of its text and lets every finger
through. It shows iOS's own menu, handles and magnifying glass, by the rules
that Apple's text fields have. It is in
`crates/i-slint-backend-winit/ios/text_input.rs`, with its rules in
`ios/text_input/touches.rs`, which `tests/ios_text_menu.rs` runs on any
computer.

Simulators have the keyboards of all languages but few of their words, so
corrections and what a keyboard suggests take a device. Record the app version,
the device, its iOS version and the keyboard.

1. In Subject and in a message, type a sentence with a mistake and accept the
   correction. Slide a finger on the space bar and type where the cursor lands.
   Hold Delete.
2. Misspell a word and tap another one twice right away. The correction should
   go to the first word, and the second one should be marked. Then tap into the
   middle of a word in another field, which should add nothing to it. Misspell
   one more word, type a space, wait a second and tap the corrected word, which
   should bring the cursor to it.
3. Repeat the first step with a Chinese, a Japanese and a Korean keyboard, and
   dictate a sentence. In the middle of a Chinese word, tap into its letters
   and type on there, then hold a finger on them and move it. The cursor should
   go along inside of the word, which should stay as it is, and so should the
   keyboard. A tap a few lines away should only finish the word, and so should
   one into another field. Pinyin stays as letters without spaces then, and
   Zhuyin becomes the first word of its list.
4. Tap where the cursor is. The menu should show, and go with the next tap. Tap
   a word twice, then three times. Hold a finger on the text and move it, which
   should show the magnifying glass and take the cursor along. The cursor
   shouldn't blink meanwhile. A finger that comes down beside the cursor should
   do that at once. As it slides a little below the line, the cursor should stay
   in that.
5. Drag the handles of a selection over a few lines and scroll the message. They
   should stay at the letters and go with them. Open an event to edit it, and
   tap a word of its description twice while no keyboard shows. The menu should
   show once the word is above the keyboard.
6. Copy text with a link and bold letters from Safari and paste it into a
   message, once more with **Paste and Match Style**, then a picture. iOS
   shouldn't ask whether the app may paste. Copy a list from a message you
   received into Notes, which should keep its bullets and bold words.
7. Close the message while the keyboard shows. The keyboard should go too, and
   so should the one of an account's form. On an iPad, press the key that hides
   the keyboard. The cursor should go with it. Switch to another app and back
   while the keyboard shows, or open and close an iPhone Duo, which should leave
   the cursor where it was. For the password of an account, choose one from
   iOS's list with its search, which the key above the keyboard opens. The field
   should then have it.

## Accounts and sign-in

Account secrets live in the Keychain, readable once the device has been
unlocked after starting up and never restored onto another device
(`src/platform/keychain.rs`).

Gmail and Outlook sign in through `ASWebAuthenticationSession`, which shows
the provider's page in a system sheet and hands its redirect back to the app
(`src/platform/web_authentication.rs`). The providers need:

- **Google** gives every platform its own OAuth client. In the Google Cloud
  project of the desktop client, create an OAuth client of type **iOS** for
  the bundle ID `com.flectar.mail` and store its ID as the
  `FLECTAR_GOOGLE_IOS_CLIENT_ID` repository secret. The client has no secret
  and redirects to its reversed client ID,
  `com.googleusercontent.apps.<id>:/oauth2redirect`.
- **Microsoft** registrations serve several platforms, so iOS reuses the one
  Android uses. Add the **iOS / macOS** platform for the bundle ID
  `com.flectar.mail` to it, which registers the redirect
  `msauth.com.flectar.mail://auth`. The iOS jobs build with
  `FLECTAR_MICROSOFT_ANDROID_CLIENT_ID`.

Local builds read `FLECTAR_GOOGLE_IOS_CLIENT_ID` and
`FLECTAR_MICROSOFT_IOS_CLIENT_ID` from the environment. Without them, people
can enter their own iOS registrations in **Sign-in settings**. Sideloading
tools may change the bundle ID when they sign the app, which neither redirect
depends on.

## Releases and the AltStore source

Tag pushes run the iOS jobs in `native-platforms.yml`, and the release
publishes `flectar-mail-<version>-ios-arm64.ipa` with its checksum and build
provenance like every other download.

Next to it, `scripts/prepare-release.py` publishes
`flectar-mail-altstore-source.json`, an
[AltStore source](https://faq.altstore.io/developers/make-a-source) that
SideStore also reads. It offers the release's IPA with its size, SHA-256 and
permissions, which both apps check before installing. People add it once from
`https://github.com/flectar/mail/releases/latest/download/flectar-mail-altstore-source.json`,
and the apps read it again from there to find updates. Every release is
published as the latest one, so that address always reaches the newest IPA.

## App Store requirements

The same app goes to the App Store, so it meets the App Store's rules in
every build:

- **Purchases.** The App Store requires its own in-app purchases for what an
  app sells, so a copy the App Store or TestFlight installed doesn't offer
  Flectar Mail Sync's web checkout. The Sync page then shows only where the
  subscription stands, without prices, the checkout, the subscription page or
  codes to redeem. Apple signs those copies and leaves out the provisioning
  profile that sideloaded copies and copies run from Xcode carry, which
  `sells_sync()` in `src/platform/ios.rs` looks for.
- **Privacy manifests.** The App Store asks why an app uses certain APIs,
  such as reading file dates or free disk space. `PrivacyInfo.xcprivacy`
  gives the app's reasons and `PDFium.xcprivacy` PDFium's, which the build
  copies into its framework. `scripts/package-ios.sh` runs
  `scripts/check-ios-privacy-manifest.py`, which reads the binaries and fails
  when they use such an API without its category in the manifest. Add the
  category with the reason that applies, from
  [Apple's list](https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api).
- **Encryption.** The app brings its own TLS and Flectar Mail Sync's
  encryption, both standard algorithms, which need no export documents
  outside France, so `ITSAppUsesNonExemptEncryption` is `false`. Before the
  App Store offers the app in France, Apple needs the French encryption
  declaration in App Store Connect. Once it has accepted it, set the key to
  `true` and add the `ITSEncryptionExportComplianceCode` Apple gives
  ([Apple's guide](https://developer.apple.com/help/app-store-connect/reference/app-information/export-compliance-documentation-for-encryption)).
- **Languages.** The app translates itself from its own catalogs, without
  the `.lproj` folders iOS looks for, so `CFBundleLocalizations` names the
  languages it is in. The App Store lists them, and iOS shows its own parts
  of the app, such as the file picker, in them. A test in
  `src/ui_language.rs` keeps the list in step with `UI_LANGUAGES` in
  `crates/flectar-mail-ui/src/languages.rs`.

## Known limitations

- Without a push server, new mail arrives when iOS runs a background app
  refresh, at times it picks from how the app is used.
- There is no App Store or TestFlight build yet, and copies signed with a free
  Apple ID expire after 7 days unless they are refreshed.
- Mobile document transfers are capped at 512 MiB, as
  [platform/README.md](../README.md#known-gaps) describes.
