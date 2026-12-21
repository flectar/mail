# iOS App Store and TestFlight

Release builds of the iPhone and iPad app are signed for the App Store and
uploaded to App Store Connect once the credentials below are in GitHub. From
there, TestFlight and App Review take the same build. Until then, and on
forks, the release has only the unsigned IPA for sideloading, as before.

This page covers signing, uploading and submitting. The App Store listing (the
name, description, keywords, privacy answers, age rating and screenshots) is
in `docs/app-store.md`.

## How a release uploads

The `ios-app` and `ios-look` jobs in `.github/workflows/native-platforms.yml`
build the app and its Apple-style look, unsigned. The `ios` job puts the look
into the app and packages both the sideloading IPA and the Xcode archive it
came from (`flectar-mail-ios-archive.zip`). None of them sees a signing or
upload credential; `ios-app` and `ios-look` get only the OAuth client IDs the
app is built with.

The `ios-app-store` job runs for release tags and for runs dispatched on
`main` with iOS included. It uses the `app-store-release` environment, which
holds the credentials. It compiles nothing and never runs the app. It signs
the archive the `ios` job packaged, so the App Store build is the very code of
the sideloading IPA. `scripts/upload-ios-app-store.sh`:

1. imports the Apple Distribution certificate into a temporary keychain, with
   a key that can sign but can't be exported, and installs the provisioning
   profile; both are removed when the script ends, whether it succeeds or not
   (`scripts/macos-signing-keychain.sh --distribution`);
2. refuses an archive ZIP that holds anything but files and folders
   (`scripts/check-macos-app-zip.py`), unpacks it, and prepares it
   (`scripts/ios-app-store.py prepare-archive`): it sets the build number
   and refuses an archive built with an Xcode older than 26, which App Store
   Connect no longer accepts;
3. exports it with `xcodebuild -exportArchive` (method `app-store-connect`,
   manual signing with the one profile) and checks the result:
   `codesign --verify --strict --deep`, the bundle ID, build number, team,
   entitlements and profile of the app, its license notices (the
   `LICENSE_FILES` of `scripts/ios-release.py`), and the team of every
   framework;
4. exports it again with destination `upload`, which validates the build
   with App Store Connect and uploads it with its debug symbols, using a team
   API key.

The job's summary names the build, and the IPA from the checked export is
kept as the run's `ios-app-store-upload` artifact for 14 days (the upload is
a second export of the same archive with the same options). It is not a
release download. The release doesn't wait for this job.

If the upload fails for a reason outside the repository, **Re-run failed
jobs** signs the same archive again; the archive is kept for 30 days, as long
as GitHub allows re-runs. A re-run uses the scripts of the original commit,
so a fix to the signing scripts needs a new run. To test one without
building the app again, dispatch **Native platform artifacts** on `main`
with the earlier run's ID in **App Store archive run ID**: that run skips
the iOS build and signs that run's archive with the current scripts. The
earlier run must be one of this workflow's runs from a dispatch on `main` or
a release tag, and `main` must contain its commit.

Apple processes a build for a few minutes to an hour after the upload. It
then shows under **TestFlight** in App Store Connect.

### Apple's agreement and GitHub

Apple's [Developer Program License Agreement](https://developer.apple.com/support/terms/apple-developer-program-license-agreement/)
limits who may hold the certificate. Section 5.1 says "You will not upload Your
Apple Certificate for App Store distribution to a cloud repository for use by a
third party", and its Service Provider exception says "You are prohibited from
providing or transferring Your Apple Certificates that are used for
distribution or submission to the App Store to a Service Provider". Section 2.9
says "You may not use a Service Provider to submit an Application to the App
Store or use TestFlight on Your behalf."

Flectar reads these as not applying to this job. GitHub only runs Flectar's own
workflow in the protected `app-store-release` environment, on a runner that
starts clean and is discarded after the job. GitHub doesn't use the certificate
itself and submits nothing. The upload is Flectar's own, with Flectar's own API
key, and a person at Flectar submits for review and manages TestFlight testers
in App Store Connect. GitHub's guide
[Installing an Apple certificate on macOS runners for Xcode development](https://docs.github.com/en/actions/how-tos/deploy/deploy-to-third-party-platforms/sign-xcode-applications)
stores the certificate and profile as GitHub secrets the same way. The same
reading covers the Developer ID certificate of the
[macOS signing setup](macos-signing.md).

### Build numbers

The App Store shows `CFBundleShortVersionString`, which holds only the
numbers of the version, so `0.1.0-beta.2` is `0.1.0` there. Every upload
needs a `CFBundleVersion` higher than the last one of that version. The job
uses `<version code>.<run number>.<attempt>`, where the version code is the
one Android uses (`scripts/android-version-code.py`), so each release and
each re-run sorts after the last. The sideloading IPA keeps the version code
alone.

### Test uploads

A run dispatched on `main` uploads with `testFlightInternalTestingOnly`, so
its build can only go to internal testers. Only a release tag uploads a build
that can go to external testers and to App Review. Dispatched runs never
reach the public.

## One-time setup

You need Python 3.11 or later, OpenSSL (any Mac, Linux, or Windows with Git
for Windows has it), and the GitHub CLI signed in with permission to manage
this repository's environments and secrets. A Mac isn't required. Do every
step on your own computer, never on a shared server, and keep every file
outside the checkout.

1. **Register the App ID and create the app record.** In
   [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/identifiers/list),
   register an explicit App ID with the bundle ID `com.flectar.mail`
   ([Register an App ID](https://developer.apple.com/help/account/identifiers/register-an-app-id)).
   The app uses no capability that needs one there. Then
   [add the app](https://developer.apple.com/help/app-store-connect/create-an-app-record/add-a-new-app)
   in App Store Connect with that bundle ID; `docs/app-store.md` has the
   answers for its fields.

2. **Create the Apple Distribution certificate and its .p12.** The Account
   Holder, an Admin or an App Manager can create it
   ([roles](https://developer.apple.com/support/roles/)). Follow either path
   below. Both end with a .p12 file holding the certificate and its private key,
   protected by a new password of at least 16 characters that you save in
   your password manager. Apple's
   [certificate types](https://developer.apple.com/help/account/reference/certificate-types)
   list Apple Distribution for App Store and TestFlight builds; don't use a
   Developer ID or Apple Development certificate.

   **With a Mac.** In Keychain Access, choose **Keychain Access › Certificate
   Assistant › Request a Certificate From a Certificate Authority**, enter
   your email address, and save the request to disk
   ([Create a certificate signing request](https://developer.apple.com/help/account/certificates/create-a-certificate-signing-request)).
   In [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list),
   add a certificate, choose **Apple Distribution**, and upload the request.
   Download the certificate and open it, which adds it to your login keychain
   next to its private key. Then, under **My Certificates**, select "Apple
   Distribution: …" and choose **File › Export Items** as Personal
   Information Exchange (.p12).

   **Without a Mac.** Make the private key and the signing request with
   OpenSSL, as for the [macOS certificate](macos-signing.md#one-time-setup).
   On Windows, run these in Git Bash:

   ```bash
   mkdir -m 700 ~/flectar-app-store && cd ~/flectar-app-store
   openssl req -new -newkey rsa:2048 -keyout distribution.key \
     -out distribution.certSigningRequest \
     -subj "/emailAddress=you@example.com/CN=Flectar Apple Distribution/C=US"
   ```

   It asks for a passphrase for the key file; use one. Upload
   `distribution.certSigningRequest` as above and download the certificate, a
   DER file usually named `distribution.cer`. Then build the .p12:

   ```bash
   openssl x509 -inform DER -in distribution.cer -out distribution.pem
   openssl pkcs12 -export -inkey distribution.key -in distribution.pem \
     -name "Apple Distribution" -out distribution.p12 \
     -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
   ```

   The three encryption options are the ones macOS's `security import` reads;
   [`macos-signing.md`](macos-signing.md#one-time-setup) explains why. Keep
   `distribution.key` with the .p12 in your backup, or delete it once the
   .p12 is backed up.

3. **Create the App Store Connect profile.** In
   [Profiles](https://developer.apple.com/account/resources/profiles/list),
   add a profile, choose **App Store Connect** under Distribution, select the
   `com.flectar.mail` App ID and the Apple Distribution certificate from step
   2, name it "Flectar Mail App Store", and download the `.mobileprovision`
   file ([Create an App Store provisioning profile](https://developer.apple.com/help/account/provisioning-profiles/create-an-app-store-provisioning-profile)).
   The Account Holder, an Admin or an App Manager can create it. A profile
   names its certificate, so a new certificate needs a new profile.

4. **Create a team API key that only uploads.** In App Store Connect, open
   **Users and Access › Integrations › App Store Connect API**, select **Team
   Keys**, and generate a key with the **Developer** role. The macOS
   notarization key is a separate key; don't reuse it. Apple's
   [Upload builds](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)
   page lists Developer among the roles that can upload, and its
   [role permissions](https://developer.apple.com/help/app-store-connect/reference/account-management/role-permissions)
   don't let a Developer add a build to an external group or submit it for
   review, which stay with you. Download the `AuthKey_<key ID>.p8` file;
   Apple offers it only once. Note the **Issuer ID** shown above the keys
   ([Creating API keys](https://developer.apple.com/documentation/appstoreconnectapi/creating-api-keys-for-app-store-connect-api)).

5. **Check all three and upload them.** From the repository root:

   ```bash
   python3 scripts/configure-app-store-signing.py \
     ~/flectar-app-store/distribution.p12 \
     ~/flectar-app-store/Flectar_Mail_App_Store.mobileprovision \
     ~/flectar-app-store/AuthKey_ABCDE12345.p8 \
     --issuer-id 00000000-0000-0000-0000-000000000000 \
     --upload
   ```

   Use your own paths and Issuer ID. The script asks for the .p12 password.
   It checks that the .p12 holds one Apple Distribution certificate from one
   of Apple's Worldwide Developer Relations authorities with its private key,
   and reads the Team ID from it. It checks that the profile is an App Store
   Connect profile of that team for `com.flectar.mail` that names this
   certificate, lists no devices and allows no debugger, and that neither
   expires within 30 days. It checks that the .p8 is a valid key. Then it
   creates or checks the `app-store-release` environment (see below), uploads
   the secrets with `gh` over stdin, and sets the repository variable. It
   prints and saves no secret. Without `--upload` it only checks.

6. **Create an internal testing group.** In App Store Connect, open the app's
   **TestFlight** tab, add an internal group, and add yourself and anyone on
   the team who should get every upload
   ([Add internal testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers)).
   Internal testers need a role in the team.

7. **Run it once before the next release.** Dispatch **Native platform
   artifacts** on `main` with only **Build the unsigned iOS app (on main,
   also upload it to TestFlight for internal testers)** on and every other
   box off. The iOS build takes about four hours. Approve the `app-store-release`
   job when it waits. It must finish green, and its summary names the build.
   Within an hour, the build shows under **TestFlight** with "Internal Only";
   install it from the TestFlight app on an iPhone.

Keep the .p12, its password, the profile and the .p8 in your secure backup.
GitHub secrets can't be read back.

### The environment

`app-store-release` admits only the default branch and `v*` tags, each run
waits for a reviewer's approval, and administrators can't bypass those rules,
as with `macos-release`. The script refuses to upload while the environment
admits any other branch or tag, has no reviewer, or lets administrators bypass
its rules. GitHub's API can't turn that last one off, so clear **Allow
administrators to bypass configured protection rules** under **Settings ›
Environments › app-store-release**, then run the script again. Never add these
secrets by hand.

| Name | Kind | Value |
| --- | --- | --- |
| `FLECTAR_APP_STORE_CERTIFICATE_BASE64` | Secret | Base64 of the Apple Distribution .p12 |
| `FLECTAR_APP_STORE_CERTIFICATE_PASSWORD` | Secret | Its password |
| `FLECTAR_APP_STORE_PROFILE_BASE64` | Secret | Base64 of the App Store Connect profile |
| `FLECTAR_APP_STORE_API_KEY_ID` | Secret | The team API key's ID |
| `FLECTAR_APP_STORE_API_ISSUER_ID` | Secret | The Issuer ID |
| `FLECTAR_APP_STORE_API_KEY_BASE64` | Secret | Base64 of `AuthKey_<key ID>.p8` |
| `FLECTAR_APP_STORE_TEAM_ID` | Repository variable | The Team ID read from the certificate |

The job uploads only when all seven are set. With none of them it skips the
upload with a notice, and with only some it fails. The certificate and the
profile must carry the Team ID in `FLECTAR_APP_STORE_TEAM_ID`.

## Releasing a build

A release tag uploads its build without the internal-only flag. Every step
after the upload is done by hand in App Store Connect, by the Account Holder,
an Admin or an App Manager. Pick one of the two below for each release.

Each build asks once for export compliance unless its Info.plist answers it.
The app uses only the encryption the system provides for HTTPS and TLS, so
it sets `ITSAppUsesNonExemptEncryption` to `false`
([Overview of export compliance](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance)).

### Public TestFlight link

For prereleases. Apple's
[App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/#beta-testing)
say "Demos, betas, and trial versions of your app don't belong on the App
Store – use TestFlight instead".

1. In the **TestFlight** tab's test information, fill in the beta app
   description, the feedback email and the contact information once
   ([Provide test information](https://developer.apple.com/help/app-store-connect/test-a-beta-version/provide-test-information)).
2. Next to **External Testing**, add a group, for example "Public beta".
   Choose **Add Builds**, select the release's build and enter **What to
   Test**; the release highlights will do. Choose **Submit Review**. Apple
   says "The first build you submit requires a full review, but later builds
   for the same version might not."
3. In the group's testers, choose **Create Public Link**, then **Open to
   Anyone**, set a tester limit if you want one, and copy the link for the
   release notes and the website
   ([Invite external testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/invite-external-testers)).

A TestFlight build expires 90 days after its upload, so each release
replaces the last one in the group.

### App Store

The same build can go to App Review, within the guideline quoted above.

1. On the app's **Distribution** tab, add an iOS version with the release's
   short version, if there isn't one, and fill in what `docs/app-store.md`
   lists.
2. In the version's **Build** section, add the release's build.
3. Under **App Store Version Release**, choose **Manually release this
   version**, so the approved version waits for you, and choose **Save**
   ([Select an App Store version release option](https://developer.apple.com/help/app-store-connect/manage-your-apps-availability/select-an-app-store-version-release-option)).
4. Choose **Add for Review**, then **Submit for Review**
   ([Submit an app](https://developer.apple.com/help/app-store-connect/manage-submissions-to-app-review/submit-an-app)).
5. Once it is approved, its status is **Pending Developer Release**. When
   the GitHub release is out, choose **Release This Version** on the
   version's page and confirm.

Once a version is approved, App Store Connect takes no new build of that
short version, so the next upload needs a higher one.

## Renewal and loss

The setup script prints when the certificate and the profile expire, and
refuses either within 30 days of it. An Apple Distribution certificate lasts
a year and its profile as long. A build already uploaded or on the App Store
keeps working when they expire; only new uploads need valid ones. Create the
next certificate and profile before then and run the setup script again.

- **The .p12 or its password is lost.** Create a new Apple Distribution
  certificate and a new profile for it, and run the setup script again.
- **The private key leaked.** Revoke the certificate in Certificates,
  Identifiers & Profiles; apps already on the App Store keep working. Then
  create a new certificate and profile and run the setup script again.
- **The .p8 is lost or leaked.** Revoke it under **Users and Access ›
  Integrations › App Store Connect API**, create a new Developer key and run
  the setup script again.

## Not yet proven

CI checks the scripts, the export options against `xcodebuild -help` on the
Xcode the job uses, and the workflow, but nothing in CI holds a real
certificate. The first run in step 7 of the setup is what shows:

- that `xcodebuild -exportArchive` signs an archive built without signing.
  If it can't, the job needs to sign the app itself with `codesign` before
  it uploads, still from the same archive;
- that App Store Connect accepts the build as it is, its privacy manifest
  and Info.plist included.

The archive is unsigned and declares no entitlements; the signed app gets
them from the profile. Adding a capability (push notifications, App Groups,
associated domains and the like) needs the signing path checked again.

Settled from Apple's documentation: a team key with the Developer role may
upload ([Upload builds](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)),
and Xcode 16 and later read profiles from
`~/Library/Developer/Xcode/UserData/Provisioning Profiles`
([Xcode 16 release notes](https://developer.apple.com/documentation/xcode-release-notes/xcode-16-release-notes)),
one of the two folders the job installs to.

References: Apple's [Distributing your app for beta testing and releases](https://developer.apple.com/documentation/xcode/distributing-your-app-for-beta-testing-and-releases),
[TestFlight overview](https://developer.apple.com/help/app-store-connect/test-a-beta-version/testflight-overview),
[TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles),
and GitHub's [deployments and environments](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments).
