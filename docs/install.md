# Installing Flectar Mail

Flectar Mail is in development and isn't stable yet. Preview builds are
published on [GitHub Releases](https://github.com/flectar/mail/releases/latest)
and [Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail). The
[README](../README.md#-get-flectar-mail) lists the files for each platform.

Except on iOS, the builds from GitHub Releases tell you when a newer version is
out. Once a day, Flectar Mail asks GitHub for the list of releases, without any
account or mail details, and a newer one shows up in the sidebar and in
Settings → About, where you can also turn the check off. Copies that update
another way, such as Google Play, the Microsoft Store package, Flathub or a
distribution's package, don't ask. A copy from Homebrew is the same file as on
GitHub, so it tells you too. Update that one with
`brew upgrade --cask flectar-mail` once Homebrew has the new version.

## Signing in to Gmail and Outlook

Choose **Continue with Outlook or Microsoft 365** on the welcome screen, or
**Add Outlook or Microsoft 365** in Settings → Accounts. This includes
Exchange Online mailboxes in Microsoft's global cloud. New accounts use
Microsoft Graph to read and send mail, even if your organization has turned
off IMAP or SMTP AUTH. Existing accounts keep their mail protocol, including
when you choose **Reconnect** in Settings → Accounts. If Microsoft blocks
SMTP AUTH, [existing Microsoft IMAP accounts can send through Graph](features.md#microsoft-graph-mail).
Exchange Server, which organizations run themselves, has no setup of its own
yet. If yours offers IMAP or POP3 with SMTP, add it through
**Connect another provider**.

Downloads from GitHub Releases and Google Play include Flectar Mail's own
Microsoft app registration. Microsoft may show Flectar as an unverified
publisher. Your organization's [Microsoft Entra consent policy](https://learn.microsoft.com/en-us/entra/identity/enterprise-apps/manage-app-consent-policies)
can require an administrator to approve the app. Switching to Graph doesn't
override that policy. For mail, Flectar requests the delegated Microsoft Graph
permissions [`Mail.ReadWrite` and `Mail.Send`](https://learn.microsoft.com/en-us/graph/permissions-reference)
and the sign-in scopes `openid`, `profile`, `email` and `offline_access`.
**Connect Outlook Contacts** requests the delegated Microsoft Graph permission
[`Contacts.ReadWrite`](https://learn.microsoft.com/en-us/graph/permissions-reference#contactsreadwrite)
separately. If your organization manages consent centrally, include it in the
app registration's delegated API permissions for users who need contact sync.
For [company directory search](carddav-contacts.md#microsoft-365-company-directory),
add the delegated Microsoft Graph permission
[`User.ReadBasic.All`](https://learn.microsoft.com/en-us/graph/permissions-reference#userreadbasicall).
Flectar Mail asks for that permission only when someone enables directory search.
**Connect OneDrive** in Files, and links to large files kept in OneDrive, request
the delegated Microsoft Graph permission
[`Files.ReadWrite`](https://learn.microsoft.com/en-us/graph/permissions-reference#filesreadwrite).
Organization policies may require administrator approval.
Connecting a calendar or [a shared mailbox](features.md#shared-mailboxes)
can also ask for additional permissions.

If you supply a Microsoft client ID, use an app registration you or your
organization set up for Flectar Mail. On desktop, register
[`http://localhost` as a redirect URI](https://learn.microsoft.com/en-us/entra/identity-platform/reply-url)
under **Mobile and desktop applications**. Leave the client secret unset.
Copying an ID from another app in Enterprise applications won't configure
that app's redirects or grant Flectar access to mail.

Choose **Connect another provider** for IMAP, POP3 or JMAP. The logos on
this button all open the same setup form. [Fastmail](https://www.fastmail.com/help/articles/1500000278342/),
[iCloud Mail](https://support.apple.com/en-us/102525) and
[Yandex Mail](https://www.yandex.com/support/yandex-360/customers/mail/en/mail-clients/others.html)
work with IMAP and an app password. For [Zoho Mail](https://www.zoho.com/mail/help/imap-access.html),
enable IMAP in your account settings if your plan supports it. [Stalwart](https://stalw.art/) also
supports JMAP. On a computer, [Proton Mail Bridge](https://proton.me/support/imap-smtp-and-pop3-setup)
requires a paid Proton Mail plan. Use the local server details and password
from Bridge.

Google OAuth verification requires an annual CASA security assessment, which
depends on sponsor support for a community project like Flectar. Until that
verification is funded and complete, a stable release with Gmail OAuth
configured by default isn't possible. You can help by
[sponsoring Flectar](https://github.com/sponsors/flectar).

Choose **Continue with Gmail**, or **Add Gmail** in Settings → Accounts, for
Google sign-in when it's configured. Otherwise the welcome screen offers
**Use a Gmail app password** for IMAP and SMTP, and **Add Gmail** asks for one
too. This also works for a Google Workspace address on your own domain.
[Google app passwords](https://support.google.com/accounts/answer/185833)
require 2-Step Verification and are unavailable on some accounts. Flectar
only needs your email address and the app password. Keep your regular
Google password private.

Use **Sign-in settings** to save your own Google or Microsoft app registration.
They open from the cog on the welcome screen and are also in Settings →
Accounts. If Microsoft sign-in isn't configured, **Set up Outlook or Microsoft
365** opens the Microsoft settings directly. Custom keys take precedence over
bundled keys. Clearing a custom client ID restores the defaults when available.
Each provider enables separately once its configuration is saved. A Google app
needs the Gmail API turned on in its Google Cloud project. Google Calendar also
needs the CalDAV API and the Google Calendar API, Google Contacts the Google
Contacts CardDAV API, and sending large files from Google Drive the Google Drive
API.

On Android, Google finds the Cloud project from the app's package name and
signing certificate rather than from a client ID, and only one project can
register each pair of them. The APKs on GitHub and Google Play are signed with
Flectar's key, which belongs to Flectar Mail's own project, so there's no
Google client ID to enter on a phone. To use your own project there, sign the
app with your own key, as described in
[Using your own Google Cloud project](#using-your-own-google-cloud-project), or
add Gmail with a Google app password.

## Windows and macOS

Windows previews are unsigned, so expect security prompts from Windows. From
0.1.0-beta.2 on, macOS downloads are signed with a Developer ID and notarized
by Apple ([macOS signing](macos-signing.md)). If you used an earlier version,
macOS asks once for each password or sign-in that Flectar Mail saved in the
keychain, so an account with its own calendar or contacts password can ask more
than once. Enter your Mac's password and choose **Always Allow**.

Install updates yourself, or let Homebrew do it with the command below. On
macOS, move Flectar Mail to the Applications folder and open it from there:
macOS may not show notifications from a copy anywhere else, such as one in a
temporary folder.

[Homebrew](https://formulae.brew.sh/cask/flectar-mail) puts Flectar Mail into
the Applications folder for you. The second command updates it:

```bash
brew install --cask flectar-mail
brew upgrade --cask flectar-mail
```

On Windows, administrators can [manage update checks](managed-settings.md)
for the setup and ZIP downloads. MSIX installations use their deployment
channel for updates.

Windows downloads come in x64 and arm64 builds. A Windows on Arm PC can run
the x64 build through emulation, but the arm64 build runs natively. The
[Microsoft Store package](microsoft-store.md) is built with every release and
is not published in the Store yet. Administrators can
[build and sign an MSIX bundle](windows-deployment.md) for Intune or a
Group Policy logon script.

On macOS, the PDF preview runs in a sandbox that can't read the installed
fonts. PDFs that don't embed their fonts are drawn with built-in fonts
instead, and Chinese, Japanese or Korean text in such fonts doesn't show in
the preview.

## Linux

### Installing a package

Each Linux package has an x64 build and an arm64 build for 64-bit Arm
computers. Run `uname -m` to see which one you need (`x86_64` or `aarch64`).
The commands below install the x64 files, and the arm64 files install the same
way.

```bash
sudo apt install ./flectar-mail-<version>-linux-x64.deb
sudo dnf install ./flectar-mail-<version>-linux-x64.rpm
sudo zypper install ./flectar-mail-<version>-linux-x64.rpm
flatpak install --user ./flectar-mail-<version>-linux-x64.flatpak
flatpak run com.flectar.mail
```

The Debian package needs Debian 12 or later, or Ubuntu 22.04 or later.

### Raspberry Pi

Use the arm64 packages with the 64-bit Raspberry Pi OS. Every release checks
that they load with the 16 KiB memory pages of the Raspberry Pi 5 kernel.
Raspberry Pi OS kernels don't include Landlock, which lets the sandboxed PDF
preview read the system fonts and nothing else. There the preview can't open
any file, so PDFs that don't embed their fonts are drawn with built-in fonts
instead.

### RPM

The RPM repository keeps Flectar Mail up to date with the rest of the
system. On Fedora and Enterprise Linux:

```bash
sudo curl -fsSLo /etc/yum.repos.d/flectar-mail.repo https://flectar.github.io/mail/rpm/flectar-mail.repo
sudo dnf install flectar-mail
```

On openSUSE:

```bash
sudo zypper addrepo https://flectar.github.io/mail/rpm/flectar-mail.repo
sudo zypper install flectar-mail
```

The first install asks you to trust the repository's signing key, "Flectar
Mail packages". Check that its fingerprint is
`01E9 ED3D E7C7 D405 C1A6  D0F0 A977 04A7 D78B 33EF` before you accept it. Its
packages and metadata are signed, and the RPM on each GitHub release is the
same signed file.

The RPMs support Fedora 43 and 44, openSUSE Tumbleweed and Leap 16.0, and Red
Hat Enterprise Linux 10 and its rebuilds, on x86_64 and aarch64. Use `dnf` on
Fedora and Enterprise Linux, and `zypper` on openSUSE. Release builds use
Fedora 43 as their compatibility baseline; each RPM must pass installation, PDF
rendering, startup, and removal checks in clean containers of every one of
them before publication, with AlmaLinux 10 standing in for Enterprise Linux.
Startup is checked on X11 and Wayland, and on Wayland only for Enterprise Linux
10, which no longer ships an X server. Enterprise Linux 9 is not supported,
because its C library is older than the one the app needs; use the Flatpak
there. If Discover reports a generic conflict, run the install command above
and include its dependency error in your bug report.

The older `0.1.0-alpha.7` RPM was built on Fedora 44 and cannot install on
Fedora 43 because it requires glibc 2.43. Install a newer release there.

### Flatpak preview

The Flatpak preview is provided as a standalone test bundle. It is not yet a
Flathub package and therefore does not receive automatic Flathub updates. It has
no tray icon, because the tray backend can't use a sandbox-safe D-Bus name yet.
Instead, **Keep running in the background** in Settings → General → System
keeps it checking for new mail after you close the window, once the
desktop's Background portal allows it. Open Flectar Mail again to bring the
window back, and press Ctrl+Q in it to quit. GNOME also lists it under
Background Apps in the system menu, where you can quit it too.
Starting automatically at sign-in goes through the same portal, and starts
without a window while **Start in the background** is on. The app icon stays orange there,
because the sandbox cannot change the launcher icon on the host.

### Snap

Flectar Mail is also on the [Snap Store](https://snapcraft.io/flectar-mail),
which keeps it up to date. The snap can't reach your [keyring](#keyring) until
you allow it, so do that before you add an account:

```bash
sudo snap install flectar-mail
sudo snap connect flectar-mail:password-manager-service
```

### Homebrew

[Homebrew](https://formulae.brew.sh/cask/flectar-mail) installs the AppImage
into `~/Applications` and adds it to the application menu. The second command
updates it:

```bash
brew install --cask flectar-mail
brew upgrade --cask flectar-mail
```

### Keyring

On Linux, passwords, OAuth tokens, and API keys are kept in the system keyring
through the freedesktop Secret Service, never in Flectar Mail's database. Any
Secret Service provider works, on any desktop or window manager, sway included:
GNOME Keyring, KWallet, or KeePassXC with its Secret Service integration turned
on. If the session has no default keyring yet, adding the first account asks
the provider to create one, and the provider asks you to choose its password.
Without a provider, adding an account stops with an error that says what is
missing, because Flectar Mail never stores secrets anywhere less safe.

While the keyring is locked, its prompt comes up once. If you dismiss it, your
accounts stay offline, and the prompt comes back when you check for mail, send
or sign in.

KeePassXC also asks before Flectar Mail may use what it saved there. With
**Remember** ticked it asks once, and keeps your answer, a denial included,
until you quit Flectar Mail or KeePassXC.

The Flatpak doesn't reach into your keyring. It asks the desktop's Secret
portal for a key that the keyring keeps for Flectar Mail alone, and keeps its
secrets in a file sealed with that key, in
`~/.var/app/com.flectar.mail/data`. GNOME Keyring and KWallet (KDE Frameworks
6.3 and later) provide the portal. GNOME Keyring's gives no key until the login
after your first keyring is created. Until then, and on desktops without the
portal, such as sway, Flectar Mail uses the keyring directly once you allow it:

```bash
flatpak override --user --talk-name=org.freedesktop.secrets com.flectar.mail
```

The Flatpak bundle from GitHub already has that access. Accounts kept in the
keyring move into the sealed file the first time they are used once the portal
gives a key, and leave the keyring.

If your keyring is reset, the sealed file can no longer be opened. Delete
`~/.var/app/com.flectar.mail/data/flectar-mail/credentials.sealed` and sign in
to your accounts again.

### Desktop portal

Linux desktop OAuth also opens the system browser through the desktop portal,
so the session needs an `xdg-desktop-portal` backend as well as the keyring
described above. Release builds stop before opening the OAuth page when secure
credential storage is unavailable, so an authorization grant can never be
completed without a safe place to persist it.

## Verifying a download

Each GitHub release includes `SHA256SUMS` and signed build-provenance
attestations. With GitHub CLI installed, verify a download with
`gh attestation verify <download> --repo flectar/mail`.

## Android

Install Flectar Mail from [Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail),
or download the signed APK from GitHub Releases.

Starting with beta 1, Android alpha, beta, release-candidate, and stable builds
use one package (`com.flectar.mail`) and one persistent signing identity. Later
versions can update the app in place and retain local data. Alpha 6 and alpha 7
used different keys and cannot update to this signing identity.

Release APKs are signed in the `android-release` GitHub environment, which
verifies the public certificate against
`platform/android/app-signing-certificate.sha256` and derives Android version
codes from the release version. Google Play signs the copies it installs with
the same key, so Play and GitHub installs update each other. A missing or
different key blocks publication. **Do not generate a replacement key or change
the pinned fingerprint for a routine release.** Password changes preserve the
identity when the original private key and certificate are retained.

See [Android signing setup and recovery](android-signing.md) for the one-time
migration command, required secrets, backups, and Play App Signing.

Local developer builds can still generate a local test key. They only update
installations signed with that same local key.

### Using your own Google Cloud project

Gmail sign-in through your own Google Cloud project needs a copy of the app
signed with your own key, since Flectar's key is registered to Flectar Mail's
project. A build from source is such a copy, and so is the published APK
signed again:

1. Create a key once, and keep it and its password. Every later version must
   be signed with the same key.

   ```bash
   keytool -genkeypair -keystore flectar-mail.keystore -alias flectar-mail \
     -keyalg RSA -keysize 4096 -validity 10000
   ```

2. Sign a copy of the APK with `apksigner` from the Android SDK build tools.

   ```bash
   apksigner sign --ks flectar-mail.keystore \
     --out flectar-mail-own-key.apk flectar-mail-<version>-android-arm64.apk
   ```

3. Uninstall the copy signed by Flectar, if the phone has one. Android installs
   an update only when the same key signed it, so this removes the app's data
   on the phone, and you add your accounts again.
4. Install your copy, with `adb install flectar-mail-own-key.apk` or by
   opening the file on the phone.
5. Open **Sign-in settings** on the welcome screen and choose Google. It shows
   the package name and your key's SHA-1 certificate fingerprint. In your
   Google Cloud project, create an OAuth client of the Android type with them,
   and turn on the Gmail API and the other APIs listed in
   [Signing in to Gmail and Outlook](#signing-in-to-gmail-and-outlook). While
   the project's consent screen is in testing, add your Google account as a
   test user.

Gmail sign-in then goes through your project, with no client ID to enter:
Google Play services finds the project from the app's signature. Outlook on
such a copy needs your own Microsoft app registration too, with the signature
hash that Sign-in settings shows under Microsoft. Sign each new version with
the same key before installing it.

## iOS

The iOS app runs on iPhone and iPad with iOS 17 or later. Apple only installs
signed apps and Flectar Mail isn't on the App Store yet, so each release
includes an unsigned `.ipa` that a sideloading tool signs with your own Apple
ID:

- [AltStore](https://altstore.io) or [SideStore](https://sidestore.io): add
  the source
  `https://github.com/flectar/mail/releases/latest/download/flectar-mail-altstore-source.json`
  in the app's **Sources** and install Flectar Mail from it. Both offer each
  new release as an update and check the download's SHA-256 before installing
  it.
- [Sideloadly](https://sideloadly.io) on Windows or macOS: install
  `flectar-mail-<version>-ios-arm64.ipa` from the
  [release](https://github.com/flectar/mail/releases/latest) with your Apple ID.

After the first install, turn on **Settings > Privacy & Security > Developer
Mode**. With a free Apple ID, sideloaded apps stop opening after 7 days unless
AltStore or SideStore refreshes them or you install them again, and only three
can be installed at once, counting AltStore or SideStore. A paid Apple
Developer Program membership extends this to a year.

Flectar Mail checks for new mail in the background when iOS lets it, and shows
notifications for it, as
[New-mail notifications](features.md#new-mail-notifications) describes.

Starting with 0.1.0-beta.2, releases sign in to Outlook with Flectar Mail's own
Microsoft app registration. For Gmail, use a Google app password or set up
Google sign-in with your own key in **Sign-in settings**. Keys there must
be iOS registrations, either a Google OAuth client of type iOS or a
Microsoft app registration with the iOS / macOS platform and the redirect
`msauth.com.flectar.mail://auth`.

## HarmonyOS and OpenHarmony

HarmonyOS and OpenHarmony have a community port maintained by
[springmin](https://github.com/springmin). It isn't part of GitHub releases;
see [platform/ohos](../platform/ohos/README.md) to build it.

## Building from source

Install the [Rust toolchain](https://rustup.rs/), then run:

```bash
cargo run --bin flectar-mail
```

On Linux, the app needs the keyring and desktop portal described above. The
iOS app builds with Xcode, as [platform/ios](../platform/ios/README.md)
describes.

Podman and Docker development shells commonly have neither the host session
D-Bus nor the host browser's loopback network. Debug builds support that setup
with a clearly marked, owner-only development credential file and an accordion
for pasting the final loopback callback URL. The file backend is excluded from
release builds.
