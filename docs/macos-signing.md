# macOS signing and notarization

Release builds of the macOS app are signed with Flectar's Developer ID and
notarized by Apple once the credentials below are in GitHub. Until then, and in
every run that can't see them (pull requests, forks, scheduled runs and runs
dispatched on other branches), the app keeps the ad-hoc signature that
`scripts/package-macos.sh` gives it. The release notes say which one shipped.

## How a release is signed

The `macos` job in `.github/workflows/native-platforms.yml` builds the app and
packages it with an ad-hoc signature, as before. It then signs that app again
with a throwaway self-signed identity, using the same scripts as a release, so
every packaging run checks the signing path. Apple rejects such an identity, so
only notarization and the Gatekeeper checks are left out there.

The `macos-release` job runs for release tags and for runs dispatched on
`main` with macOS included. It uses the `macos-release` environment, which
holds the credentials, and compiles nothing. For each architecture,
`scripts/sign-macos-release.sh`:

1. imports the certificate into a temporary keychain and deletes it when the
   job ends (`scripts/macos-signing-keychain.sh`);
2. signs every nested code item first, deepest first, then the app, with the
   hardened runtime and a secure timestamp (`scripts/sign-macos-app.sh`). It
   doesn't use `codesign --deep` to sign;
3. runs the PDF preview test on the signed app;
4. notarizes the app with `xcrun notarytool submit --wait`, prints the notary
   log, and staples the ticket to the app;
5. builds the ZIP and the disk image from the stapled app, signs the disk
   image, notarizes it and staples it;
6. checks both downloads: `codesign --verify --strict`, `xcrun stapler
   validate`, and Gatekeeper's `spctl --assess` (type execute for the app from
   the ZIP, type open with the primary signature for the disk image). Any
   failure fails the job, and the release with it.

A ZIP can't hold a stapled ticket, which is why the app is stapled before it
is zipped. The two notarizations usually take a few minutes each.

### Library validation

Without credentials, the ad-hoc app keeps
`platform/macos/flectar-mail.entitlements`, which turns off library validation
so the PDF worker can load PDFium. The Developer ID app is signed without it.
Apple's documentation of that entitlement says the hardened runtime's library
validation "prevents a program from loading frameworks, plug-ins, or libraries
unless they're either signed by Apple or signed with the same Team ID as the
main executable". One Team ID signs the app and PDFium, so PDFium loads with
library validation on. `sign-macos-app.sh` fails if any signature has another
Team ID or if the app still carries the entitlement, and step 3 above runs the
worker to show that PDFium loads.

## One-time setup

You need a Mac with Xcode or its command line tools, Python 3.11 or later, and
the GitHub CLI signed in with permission to manage this repository's
environments and secrets. Keep every file below outside the checkout.

1. **Create the Developer ID Application certificate.** Only the Account Holder
   can. In Keychain Access, choose **Keychain Access › Certificate Assistant ›
   Request a Certificate From a Certificate Authority**, enter your email
   address, and save the request to disk. In
   [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list),
   add a certificate, choose **Developer ID Application**, keep the G2 Sub-CA,
   and upload the request. Download the certificate and open it, which adds it
   to your login keychain next to its private key.
2. **Export it as a .p12.** In Keychain Access, under **My Certificates**, select
   "Developer ID Application: …" and choose **File › Export Items** as
   Personal Information Exchange (.p12). Use a new password of at least 16
   characters and save it in your password manager.
3. **Create a team API key for the notary service.** In App Store Connect, open
   **Users and Access › Integrations › App Store Connect API**, request access
   if it asks, select **Team Keys**, and generate a key. The **Developer** role
   is enough. Apple's [roles](https://developer.apple.com/help/account/manage-your-team/roles/)
   grant "Notarize software" to Account Holder, Admin, App Manager and
   Developer, and its guide to
   [creating API keys](https://developer.apple.com/documentation/appstoreconnectapi/creating-api-keys-for-app-store-connect-api)
   says "the roles that apply to keys are the same roles that apply to users
   on your team". It has to be a team key, because "Individual keys aren't
   able to use … `notaryTool`". Download the `AuthKey_<key ID>.p8` file; Apple
   offers it only once. Note the **Issuer ID** shown above the keys.
4. **Check both and upload them.** From the repository root:

   ```bash
   python3 scripts/configure-macos-signing.py \
     ~/Documents/flectar-signing/developer-id.p12 \
     ~/Documents/flectar-signing/AuthKey_ABCDE12345.p8 \
     --issuer-id 00000000-0000-0000-0000-000000000000 \
     --upload
   ```

   Use your own paths and Issuer ID. The script asks for the .p12 password. It
   checks that the .p12 holds one Developer ID Application certificate from
   Apple's Developer ID G2 authority with its private key, reads the Team ID
   from it, checks the .p8 key, and asks the notary service whether it accepts
   the key. Then it creates the `macos-release` environment (see below) and
   uploads the secrets with `gh`, over stdin. It prints and saves no secret.
   Without `--upload` it only checks.
5. **Run it once before the next release.** Dispatch **Native platform
   artifacts** on `main` with **Build macOS packages** on, and approve the
   `macos-release` jobs. Both must finish green, and their logs show the
   notary service's answer and Gatekeeper's `source=Notarized Developer ID`.
   Download a DMG from the run's artifacts and open it on a Mac to see that
   macOS opens the app without a warning.

Keep the .p12, its password and the .p8 in your secure backup. GitHub secrets
can't be read back.

### The environment

`macos-release` admits only the default branch and `v*` tags, and each run
waits for a reviewer's approval, as `android-release` does. If the
environment exists with branch rules, the script keeps them. If GitHub created
it without rules (a workflow run that names a missing environment does that),
the script adds the rules and keeps its reviewers.

| Name | Kind | Value |
| --- | --- | --- |
| `FLECTAR_MACOS_CERTIFICATE_BASE64` | Secret | Base64 of the Developer ID Application .p12 |
| `FLECTAR_MACOS_CERTIFICATE_PASSWORD` | Secret | Its password |
| `FLECTAR_MACOS_NOTARY_KEY_ID` | Secret | The team API key's ID |
| `FLECTAR_MACOS_NOTARY_ISSUER_ID` | Secret | The Issuer ID |
| `FLECTAR_MACOS_NOTARY_KEY_BASE64` | Secret | Base64 of `AuthKey_<key ID>.p8` |
| `FLECTAR_MACOS_TEAM_ID` | Variable | The Team ID read from the certificate |

The job signs only when all six are set, and fails when only some are. The
certificate must carry the Team ID in `FLECTAR_MACOS_TEAM_ID`.

## Renewal and loss

The setup script prints the certificate's expiry date, and refuses one that
expires within 30 days. Apple's [Developer ID](https://developer.apple.com/support/developer-id/)
page says that as long as the certificate "was valid when you compiled your
app, then users can download and run your app, even after the expiration date
of the certificate". Create the next one before it expires, export it, and run
the setup script again. If a key is lost or leaked, revoke the certificate or
API key in Apple's portal, create a new one and run the script again.

On a Mac that ran an ad-hoc build, the first Developer ID build may ask once
for access to the account passwords it stored in the keychain, as each ad-hoc
update did. Later Developer ID updates keep that access.

References: Apple's [Notarizing macOS software before distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution),
[Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow),
[Resolving common notarization issues](https://developer.apple.com/documentation/security/resolving-common-notarization-issues),
[TN3147](https://developer.apple.com/documentation/technotes/tn3147-migrating-to-the-latest-notarization-tool),
the [hardened runtime](https://developer.apple.com/documentation/security/hardened-runtime), and the
`codesign`, `notarytool` and `stapler` manual pages.
