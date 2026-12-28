# macOS signing and notarization

From 0.1.0-beta.2 on, release builds of the macOS app are signed with Flectar's
Developer ID and notarized by Apple. Runs dispatched on other branches
can't see the credentials below, so their app keeps the ad-hoc
signature that `scripts/package-macos.sh` gives it. Pull requests build no macOS
app, and of the nightly runs only Sunday's does, without signing it.

## How a release is signed

In `.github/workflows/native-platforms.yml`, the `macos-build` jobs build the
app for Apple silicon and for Intel, both on Intel Macs. The `macos` job
packages each with an ad-hoc signature, on an Intel Mac too. It then signs that
app again with a throwaway self-signed identity, using the same scripts as a
release, so every packaging run checks the signing path. Apple rejects such an
identity, so only notarization and the Gatekeeper checks are left out there.
The job runs the Intel app before and after that. It can't run the Apple
silicon app, so nothing has run that one when the signing asks for its
approval: `macos-release-check` is its first test, before anything is
published. Waiting for an Apple silicon Mac here would hold up the approval.

The `macos-release` job runs for release tags and for runs dispatched on
`main` with macOS included. It uses the `macos-release` environment, which
holds the credentials. It compiles nothing and never runs the app or anything
else from the build, because the app comes from a job that compiled every
dependency. For each architecture, `scripts/sign-macos-release.sh`:

1. imports the certificate into a temporary keychain, with a key that can sign
   but can't be exported, and deletes the keychain when the script ends,
   whether it succeeds or fails (`scripts/macos-signing-keychain.sh`);
2. refuses an app ZIP that holds anything but files and folders inside the
   app's folder (`scripts/check-macos-app-zip.py`), unpacks it, and signs
   every nested code item first, deepest first, then the app, with the
   hardened runtime and a secure timestamp (`scripts/sign-macos-app.sh`). It
   doesn't use `codesign --deep` to sign;
3. uploads the app with `xcrun notarytool submit`, waits for Apple's answer with
   `xcrun notarytool wait`, prints the notary log, and staples the ticket to the
   app;
4. builds the ZIP and the disk image from the stapled app, signs the disk
   image, notarizes it and staples it;
5. checks both downloads: `codesign --verify --strict`, `xcrun stapler
   validate`, and Gatekeeper's `spctl --assess` (type execute for the app from
   the ZIP, type open with the primary signature for the disk image). Any
   failure fails the job, and the release with it.

Fetching a timestamp or checking a ticket can fail when the connection to Apple
drops. The script tries again for about eight minutes, and any other failure
stops it at once (`scripts/retry-apple-service.sh`). It also starts an upload
to the notary service again, up to six times within 15 minutes, unless Apple
refused it. Then it waits up to 60 minutes for Apple's answer.

A ticket can't be stapled to a ZIP, which is why the app is stapled before it
is zipped. The two notarizations usually take a few minutes each.

Then the `macos-release-check` job, which can't see any secret, unpacks each
ZIP as people get it, checks the ticket and asks Gatekeeper again on the kind
of Mac the app is for, and runs the PDF preview and look tests on the app
inside. In a run that signs nothing it runs them on the ad-hoc app. No job that
holds the secrets runs the app. A release publishes only when both
architectures pass. These jobs must stay on GitHub-hosted runners, which
start clean for every job.

### Which Mac jobs go first

GitHub gives the organization five Macs at once
([Actions limits](https://docs.github.com/en/actions/reference/limits#job-concurrency-limits-for-github-hosted-runners))
and promises no order for the jobs that wait. A release starts the four Mac
builds and the iPhone app first. The `first-macs` job holds back the iPhone
app's Apple-style look and the Apple lints until each of those five has a Mac
or is over (`scripts/wait-for-first-macs.py`). It also lets them go once two of
the five are over, because the three that are left and these two then have a Mac
each. As a last resort it gives up after three hours. If it fails, only the
order is lost. Runs without a tag have no such job.

The lints don't run at all when they have passed on the tagged commit on
`main`, in the push's own run or in an **Apple lints** run started by hand on
`main` (`scripts/apple-lints-passed.py`). A release asks that when `first-macs`
is done.

So before tagging, let the lints of the commit's own run on `main` finish. If
that run was cancelled, start **Actions › Apple lints › Run workflow** on `main`
while the commit is still its newest, and tag when it has passed. A tag without
them still works and has its Mac apps as early, but it lints after the first
builds, where a warning costs the release. Don't tag while other runs hold Macs,
Sunday's packaging run included.

### The Intel Macs

Building on Intel Macs is a bridge until autumn 2027. GitHub
[ends Intel on macOS](https://github.blog/changelog/2025-09-19-github-actions-macos-13-runner-image-is-closing-down/)
when it retires its macOS 15 images, and it removes those on November 29, 2027
([actions/runner-images#15456](https://github.com/actions/runner-images/issues/15456)).
Jobs on macOS 15 already fail in announced windows from November 1, 2027. The
label `macos-26-intel`, which the iOS builds use, came after that notice, and
GitHub has published no later end for it, so plan for it to go as well.

Before then:

- The builds, the lints and the signing have to be back on Apple silicon. Rust
  builds for either kind of Mac on both, so that takes a change of `runs-on`,
  and for the lints one compiler at a time again, since GitHub's Apple silicon
  Macs have half the memory.
- The `macos` job has to package the Apple silicon app on Apple silicon again,
  and can then test it as well.
- The jobs that run the Intel app, `macos` and `macos-release-check`, need
  another way to test it, because GitHub will have no Intel Mac left.

### Library validation

Without credentials, the ad-hoc app keeps
`platform/macos/flectar-mail.entitlements`, which turns off library validation
so the PDF worker can load PDFium. The Developer ID app is signed without it.
Apple's documentation of that entitlement says the hardened runtime's library
validation "prevents a program from loading frameworks, plug-ins, or libraries
unless they're either signed by Apple or signed with the same Team ID as the
main executable". One Team ID signs the app and PDFium, so PDFium loads with
library validation on. `sign-macos-app.sh` fails if any signature has another
Team ID or if the app still carries the entitlement, and `macos-release-check`
runs the worker to show that PDFium loads.

## One-time setup

You need Python 3.11 or later, OpenSSL (any Mac, Linux, or Windows with Git
for Windows has it), and the GitHub CLI signed in with permission to manage
this repository's environments and secrets. A Mac isn't required. Do every
step on your own computer, never on a shared server, and keep every file
outside the checkout.

1. **Create the Developer ID Application certificate and its .p12.** Only the
   Account Holder can create the certificate
   ([Developer ID certificates](https://developer.apple.com/help/account/certificates/create-developer-id-certificates)).
   Follow either path below. Both end with a .p12 file holding the certificate
   and its private key, protected by a new password of at least 16 characters
   that you save in your password manager.

   **With a Mac.** In Keychain Access, choose **Keychain Access › Certificate
   Assistant › Request a Certificate From a Certificate Authority**, enter
   your email address, and save the request to disk
   ([Create a certificate signing request](https://developer.apple.com/help/account/certificates/create-a-certificate-signing-request)).
   In [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list),
   add a certificate, choose **Developer ID Application** (with the G2 Sub-CA
   if it asks), and upload the request. Download the certificate and open it,
   which adds it to your login keychain next to its private key. Then, under
   **My Certificates**, select "Developer ID Application: …" and choose
   **File › Export Items** as Personal Information Exchange (.p12).

   **Without a Mac.** Make the private key and the signing request with
   OpenSSL. Apple's page on signing requests shows the same `openssl req`
   form for other certificate types, and Keychain Access makes a 2048-bit RSA
   key. On Windows, run these in Git Bash:

   ```bash
   mkdir -m 700 ~/flectar-signing && cd ~/flectar-signing
   openssl req -new -newkey rsa:2048 -keyout developer-id.key \
     -out developer-id.certSigningRequest \
     -subj "/emailAddress=you@example.com/CN=Flectar Developer ID/C=US"
   ```

   It asks for a passphrase for the key file; use one, since this key is what
   signs the app. Upload `developer-id.certSigningRequest` in Certificates,
   Identifiers & Profiles as above and download the certificate, a DER file
   usually named `developerID_application.cer`. Then build the .p12:

   ```bash
   openssl x509 -inform DER -in developerID_application.cer -out developer-id.pem
   openssl pkcs12 -export -inkey developer-id.key -in developer-id.pem \
     -name "Developer ID Application" -out developer-id.p12 \
     -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
   ```

   It asks for the key's passphrase and then for the new .p12 password. The
   three encryption options matter with OpenSSL 3: its
   [pkcs12 manual](https://docs.openssl.org/3.0/man1/openssl-pkcs12/) says it
   encrypts with "AES-256-CBC with PBKDF2" and a SHA256 MAC by default, and
   these options choose the older triple DES and SHA-1 encryption that macOS's
   `security import` reads. The CI check (`scripts/test-macos-signing.sh`)
   builds its throwaway .p12 with these exact commands and imports it on
   GitHub's macOS runner, and it reports whether that macOS also reads the
   default format. Keep `developer-id.key` with the .p12 in your backup, or
   delete it once the .p12 is backed up, since the .p12 holds the same key.

2. **Create a team API key for the notary service.** In App Store Connect, open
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
3. **Check both and upload them.** From the repository root:

   ```bash
   python3 scripts/configure-macos-signing.py \
     ~/flectar-signing/developer-id.p12 \
     ~/flectar-signing/AuthKey_ABCDE12345.p8 \
     --issuer-id 00000000-0000-0000-0000-000000000000 \
     --upload
   ```

   Use your own paths and Issuer ID. The script asks for the .p12 password. It
   checks that the .p12 holds one Developer ID Application certificate from
   Apple's Developer ID G2 authority with its private key, reads the Team ID
   from it, and checks the .p8 key. On a Mac with Xcode's tools it also asks
   the notary service whether it accepts the key; elsewhere the run in step 4
   shows that. It runs on macOS, Linux and Windows, and `--openssl PATH`
   names the OpenSSL program if it isn't on the PATH. Then it creates or
   checks the `macos-release` environment (see below), uploads the secrets
   with `gh` over stdin, and sets the repository variable. It prints and saves
   no secret. Without `--upload` it only checks.
4. **Try the credentials on a test app.** Run this first after the setup and
   after every new certificate or key. In the repository, open **Actions ›
   macOS signing › Run workflow**, keep the branch `main` and start it. Then
   open the run, choose **Review deployments**, tick `macos-release` and
   choose **Approve and deploy**. The job builds a tiny app and puts it through
   `scripts/sign-macos-release.sh` as a release does. It shows that the
   certificate signs, the notary service accepts the key and the app, stapling
   works, and Gatekeeper answers `source=Notarized Developer ID`. It uploads
   and publishes nothing.

   Apple usually answers within 15 minutes, but it can hold the first
   submissions of a new team or a new app for a day or two. The job then stops
   after 60 minutes with "Apple has not finished with submission …". Nothing
   is wrong with the setup. Wait a day before you start it again.

   If the notary service answers 403 with "A required agreement is missing or
   has expired", the Account Holder has to accept the open agreement in the
   developer account or App Store Connect first.
5. **Then run the whole build once before the next release.** Dispatch
   **Native platform artifacts** on `main` with only **Build macOS packages**
   on and every other box off; the defaults would also run the Android release
   signing and its approval. Approve the `macos-release` jobs. Both must finish green, and
   their logs show the notary service's answer and Gatekeeper's
   `source=Notarized Developer ID`. The `macos-release-check` jobs then run
   the PDF preview test on the signed apps and must pass too. Download a DMG
   from the run's artifacts and open it on a Mac to see that macOS opens the
   app without a warning.

Keep the .p12, its password and the .p8 in your secure backup. GitHub secrets
can't be read back.

Storing the certificate as a GitHub secret follows Flectar's reading of Apple's
developer agreement, which
[iOS App Store and TestFlight](ios-app-store.md#apples-agreement-and-github)
explains.

### The environment

`macos-release` admits only the default branch and `v*` tags, each run waits
for a reviewer's approval, and administrators can't bypass those rules, as with
`android-release`. Run the setup script before the first release that includes
this job. If a release ran first, GitHub created the environment without any
rules, and the script adds them before it uploads anything. The script refuses
to upload while the environment admits any other branch or tag, has no
reviewer, or lets administrators bypass its rules. GitHub's API can't turn that
last one off, so clear **Allow administrators to bypass configured protection
rules** under **Settings › Environments › macos-release**, then run the script
again. Never add these secrets by hand.

| Name | Kind | Value |
| --- | --- | --- |
| `FLECTAR_MACOS_CERTIFICATE_BASE64` | Secret | Base64 of the Developer ID Application .p12 |
| `FLECTAR_MACOS_CERTIFICATE_PASSWORD` | Secret | Its password |
| `FLECTAR_MACOS_NOTARY_KEY_ID` | Secret | The team API key's ID |
| `FLECTAR_MACOS_NOTARY_ISSUER_ID` | Secret | The Issuer ID |
| `FLECTAR_MACOS_NOTARY_KEY_BASE64` | Secret | Base64 of `AuthKey_<key ID>.p8` |
| `FLECTAR_MACOS_TEAM_ID` | Repository variable | The Team ID read from the certificate |

On a tag, release preflight stops immediately if the repository variable
`FLECTAR_MACOS_TEAM_ID` is empty. The certificate must belong to that team.
The `macos-release` jobs require all six settings. A manual run on `main`
can keep the ad-hoc builds if all six are absent.

After repairing the settings, rerun the failed preflight or both
`macos-release` jobs, as appropriate. Rerunning the publication job alone
would reuse the old files. Before staging any download,
`scripts/prepare-release.py` checks that both signing jobs recorded
`developer-id` after checking the ZIP and disk image.

## Renewal and loss

The setup script prints the certificate's expiry date, and refuses one that
expires within 30 days. Apple's [Developer ID](https://developer.apple.com/support/developer-id/)
page says that as long as the certificate "was valid when you compiled your
app, then users can download and run your app, even after the expiration date
of the certificate". Create the next one before it expires, export it, and run
the setup script again, then the check on the test app (step 4 above).

A Developer ID certificate can't be revoked in the developer account. Apple's
[Revoking privileges](https://developer.apple.com/help/account/reference/revoking-privileges)
page says to ask product-security@apple.com instead, and that once it is
revoked, "users can no longer install apps that have been signed with that
certificate". Copies already installed stop launching too. An account can
hold up to five Developer ID Application certificates.

- **The .p12 or its password is lost.** Create a new Developer ID Application
  certificate and run the setup script again. Don't revoke the old one.
- **The private key leaked.** Ask Apple at product-security@apple.com to revoke
  the certificate. Apple's
  [Developer ID](https://developer.apple.com/help/account/certificates/create-developer-id-certificates)
  page says an app signed with a revoked certificate "can no longer be
  installed nor launch if it's already installed", so every release signed
  with it stops working, copies already installed included. Then create a new
  certificate, run the setup script again, and publish a release signed with
  the new one.
- **The .p8 is lost or leaked.** Revoke it under **Users and Access ›
  Integrations › App Store Connect API**, create a new team key and run the
  setup script again.

On a Mac that ran an ad-hoc build, the first Developer ID build may ask once
for access to the account passwords it stored in the keychain, as each ad-hoc
update did. Later Developer ID updates keep that access.

References: Apple's [Notarizing macOS software before distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution),
[Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow),
[Resolving common notarization issues](https://developer.apple.com/documentation/security/resolving-common-notarization-issues),
[TN3147](https://developer.apple.com/documentation/technotes/tn3147-migrating-to-the-latest-notarization-tool),
the [hardened runtime](https://developer.apple.com/documentation/security/hardened-runtime), and the
`codesign`, `notarytool` and `stapler` manual pages.
