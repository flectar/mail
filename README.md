<div align="center">
  <img src="resources/app-icon/flectar-mail-masked.png" width="88" alt="Flectar Mail logo">
  <h1 align="center">
    Flectar Mail
  </h1>
  <p>
    <strong>English</strong> · <a href="docs/readme/README.es.md">Español</a> · <a href="docs/readme/README.de.md">Deutsch</a> ·
    <a href="docs/readme/README.fr.md">Français</a> · <a href="docs/readme/README.pt_BR.md">Português (Brasil)</a> · <a href="docs/readme/README.ru.md">Русский</a> ·
    <a href="docs/readme/README.hi.md">हिन्दी</a> · <a href="docs/readme/README.ar.md">العربية</a> · <a href="docs/readme/README.zh_Hans.md">简体中文</a>
  </p>
  <div align="center">
    <h3>Email, made fast again</h3>
    <p>Built from the ground up for speed. Flectar Mail delivers native performance, instant startup, and about 20 MB of private memory at idle.</p>
  </div>
  <p>
    <a href="https://flectar.com">Website</a> ·
    <a href="#-get-flectar-mail">Download</a> ·
    <a href="https://github.com/flectar/mail/issues">Report an issue</a> ·
    <a href="CONTRIBUTING.md">Contribute</a>
  </p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/flectar/mail?style=flat&label=license&color=2563eb" alt="License: AGPL-3.0"></a>
    <a href="https://github.com/flectar/mail/releases"><img src="https://img.shields.io/github/downloads/flectar/mail/total?style=flat&label=downloads&color=16a34a" alt="Downloads across all releases"></a>
    <a href="https://github.com/flectar/mail/releases"><img src="https://img.shields.io/github/v/release/flectar/mail?display_name=tag&include_prereleases&sort=semver&style=flat&label=release&color=0ea5e9" alt="Latest release"></a>
    <a href="https://translate.flectar.com/engage/flectar-mail/"><img src="https://translate.flectar.com/widget/flectar-mail/svg-badge.svg" alt="Translation status"></a>
    <a href="https://discord.gg/Jk5TUhwdUx"><img src="https://img.shields.io/badge/chat-Discord-5865f2?style=flat&logo=discord&labelColor=white" alt="Chat on Discord"></a>
    <a href="https://rustyard.store/apps/flectar-mail/"><img src="https://rustyard.store/badge.svg" alt="Listed on Rustyard"></a>
  </p>
  <p>
    <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/language-Rust%201.97%2B-dea584?style=flat" alt="Language: Rust 1.97+"></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-475569?style=flat" alt="Platforms: Windows, macOS, Linux, Android, iOS">
  </p>
</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-light.png">
  <img src="resources/screenshots/desktop-light.png" alt="Flectar Mail on macOS showing the unified inbox and message view">
</picture>

Flectar Mail is a lightweight, native home for your email, calendars, and
contacts. It is engineered to open instantly, stay responsive, and use a
fraction of the memory of a typical web-based mail client.

## 🎨 Looks

Flectar Mail has a look of its own, the one above and in the other pictures
on this page. On Omarchy it can follow the system's theme, from **Look** in
its [appearance settings](docs/features.md#appearance). From 0.1.0-beta.2 on,
the downloads for Windows, macOS, iOS and Android also carry the look of their
own system, in the design of Windows 11, of Apple's systems or of Android,
each with that system's font, icons and window. **Look** chooses it there
too, and Flectar Mail's own look stays the default. A build from source has
one look, set by a [build option](docs/design-system.md#looks).

<table>
  <thead>
    <tr>
      <th width="50%">Windows-style</th>
      <th width="50%">Material-style, on a tablet</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/windows-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/windows-light.png">
          <img src="resources/screenshots/looks/windows-light.png" alt="Flectar Mail in the Windows-style look, on Windows 11's Mica" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/material-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/material-light.png">
          <img src="resources/screenshots/looks/material-light.png" alt="Flectar Mail on a tablet in the Material-style look" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <thead>
    <tr>
      <th width="50%">Apple-style</th>
      <th width="50%">Omarchy</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/apple-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/apple-light.png">
          <img src="resources/screenshots/looks/apple-light.png" alt="Flectar Mail in the Apple-style look on macOS" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/omarchy-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/omarchy-light.png">
          <img src="resources/screenshots/looks/omarchy-light.png" alt="Flectar Mail in the colors of an Omarchy theme" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <thead>
    <tr>
      <th width="33.33%">Flectar Mail's own, on a phone</th>
      <th width="33.33%">Material-style, on a phone</th>
      <th width="33.33%">Apple-style, on a phone</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/mobile-light.png">
          <img src="resources/screenshots/mobile-light.png" alt="Flectar Mail on a phone in its own look" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/material-mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/material-mobile-light.png">
          <img src="resources/screenshots/looks/material-mobile-light.png" alt="Flectar Mail on a phone in the Material-style look" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/looks/apple-mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/looks/apple-mobile-light.png">
          <img src="resources/screenshots/looks/apple-mobile-light.png" alt="Flectar Mail on a phone in the Apple-style look" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

## ❓ Why Flectar Mail?

| Benefit | Details |
| --- | --- |
| **Fast from the first click** | A native interface and local-first data path get you to your inbox without waiting on a browser runtime. |
| **About 20 MB of private memory at idle** | About 60 MB counting its code and libraries, and less than a twelfth of Thunderbird's private memory with the same mailbox. See [Performance](#-performance). |
| **Everything in one place** | Move between mail, calendars, and contacts without stitching together separate apps. |
| **Offline by design** | Your mailbox and calendar are stored locally, so your synced data stays useful without a connection. |
| **Works with your accounts** | Gmail, Outlook and Microsoft 365, or standards-based IMAP, POP3, SMTP, JMAP, CalDAV, and CardDAV services. |
| **Privacy-conscious defaults** | Remote images are blocked until you allow them, so tracking pixels can't report when you read a message. |
| **Security by architecture** | Email is never opened in a WebView. A Rust-native pipeline renders its HTML and CSS without running email scripts, avoiding the embedded-browser attack surface. |
| **An experimental Rust renderer** | Rendering email without a browser engine is new territory. Complex messages may not render correctly yet while compatibility improves. |
| **Made for every screen** | Spacious and minimal desktop layouts share the same experience as the touch-friendly compact interface. |
| **Native and open source** | Built from the ground up with Rust, not a browser wrapped in a window, and released under the AGPLv3. |

## ⚡ Performance

<picture>
  <source media="(prefers-color-scheme: dark) and (min-width: 768px)" srcset="resources/charts/performance-dark.svg">
  <source media="(prefers-color-scheme: light) and (min-width: 768px)" srcset="resources/charts/performance-light.svg">
  <source media="(prefers-color-scheme: dark)" srcset="resources/charts/performance-narrow-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="resources/charts/performance-narrow-light.svg">
  <img src="resources/charts/performance-light.svg" alt="Bar charts of private memory, start, opening a message and processor time at rest for nine email clients, with Flectar Mail lowest in each">
</picture>

The charts compare nine email clients on the same Linux computer with the same
mailbox. Shorter bars are better, and each percentage shows how much more memory
or time an app needs than Flectar Mail. The times for the start and the click
are medians of several tries. The [performance page](docs/performance.md) has
all the figures as tables to copy and explains how we measure.

### How it compares

The charts above compare memory and speed. This table compares features with
Thunderbird 162, Evolution 3.62, Geary 51 and Mailspring 2.0.3, as of December
2026. All five are open source, run on Linux and work with IMAP.

| Feature | Flectar&nbsp;Mail | Thunderbird | Evolution | Geary | Mailspring |
| --- | :-: | :-: | :-: | :-: | :-: |
| Windows and macOS | ✅ | ✅ | ❌ | ❌ | ✅ |
| Android | ✅ | ✅ | ❌ | ❌ | ❌ |
| iPhone and iPad | ✅¹ | ❌ | ❌ | ❌ | ❌ |
| Encrypted sync of accounts and settings | ✅² | ❌ | ❌ | ❌ | ❌ |
| Works without a browser engine | ✅ | ❌ | ❌ | ❌ | ❌ |
| Calendar and address book | ✅ | ✅ | ✅ | ❌ | ✅ |
| Tasks | ❌ | ✅ | ✅ | ❌ | ❌ |
| Unified inbox | ✅ | ✅ | ✅³ | ❌ | ✅ |
| Snooze | ✅ | 🧩 | ❌ | ❌ | ✅⁴ |
| Send later | ✅ | 🧩 | ❌ | ❌ | ✅⁴ |
| Microsoft 365 | ✅ | ✅ | ✅ | ❌ | ✅ |
| Exchange Server | ❌ | ✅ | ✅ | ❌ | ❌ |
| POP3 | ✅ | ✅ | ✅ | ❌ | ❌ |
| JMAP | ✅ | ❌ | ❌ | ❌ | ❌ |
| OpenPGP | ✅⁵ | ✅ | ✅ | ❌ | ❌ |
| S/MIME | ❌ | ✅ | ✅ | ❌ | ❌ |
| Remote images blocked by default | ✅ | ✅ | ✅ | ✅ | ❌ |
| Native looks on Windows and macOS (WinUI, AppKit) | ✅⁶ | ❌ | ❌ | ❌ | ❌ |
| Add-ons | ❌ | ✅ | ✅ | ❌ | ✅ |
| Stable release | ❌ | ✅ | ✅ | ✅ | ✅ |

🧩 With an add-on. ¹ Sideloaded. ² [Flectar Mail
Sync](docs/features.md#flectar-mail-sync), a paid extra with a free trial, also
syncs signatures, snoozes and scheduled emails. ³ As a search folder you set up.
⁴ Up to 15 snoozes and 5 scheduled emails a week without Pro. ⁵ On desktop. ⁶
Chosen in Settings, also on iOS and Android ([pictures](#-looks)).

This table shows how some clients are built and how they render email.

| Email client | Interface | Renders email with | Platforms |
| --- | --- | --- | --- |
| **Flectar Mail** | Native Rust app | Blitz, a Rust HTML/CSS renderer; no WebView | Windows, macOS, Linux, Android, iOS (sideloaded) |
| Thunderbird | Gecko-based desktop app | Gecko | Windows, macOS, Linux, Android |
| Outlook for Windows | Windows shell with a web UI | Microsoft Edge WebView2 | Windows |
| Spark | Electron app | Chromium | macOS, Windows, iOS, Android |
| Aerion | Go app with a Wails web UI | System WebView | Linux, macOS, Windows |
| Gmail in a browser tab | Web app | Chrome or another browser | Web |

## ✨ Features

| Feature | What it does |
| --- | --- |
| [Conversation threads](docs/features.md#conversation-threads) | Groups replies in chronological order, with full keyboard navigation. You can turn it off. |
| [Tabs](docs/features.md#tabs) | Browser-style tabs that remember their place, with shortcuts on desktop and a tab switcher on phones. |
| [Profiles and account colors](docs/features.md#profiles-and-account-colors) | Groups accounts into profiles such as Work or Personal and color-codes every message. |
| [Appearance](docs/features.md#appearance) | Full or minimal layout, light or dark theme, color palettes, sender avatars and app icon colors. |
| [Frameless window](docs/features.md#frameless-window) | Window controls in the toolbar that keep each platform's behavior. |
| [Calendar, contacts, and files](docs/features.md#calendar-contacts-and-files) | CalDAV and CardDAV sync, JMAP and WebDAV files, attachment search, offline files and previews. |
| [Signatures and OpenPGP](docs/features.md#signatures-and-openpgp) | Named signatures, and OpenPGP/MIME signing and encryption on desktop through GnuPG. |
| [Translation](docs/features.md#translation) | Translates messages with a service you choose, such as Google Translate through the [Cloud Translation API](https://cloud.google.com/translate). |
| [Storage and backups](docs/features.md#storage-and-backups) | Space used per type, database snapshots, account backups and POP3 server rules. |
| [Importing accounts and mail](docs/features.md#importing-accounts-and-mail) | Thunderbird, K-9 Mail, mbox, `.eml`, Outlook `.msg`, maildir, Apple Mail and ZIP archives. |
| [HTML rendering](docs/features.md#html-rendering) | Email HTML rendered in Rust with Blitz, on the CPU or the GPU. |

### Full and minimal workspaces

<table>
  <thead>
    <tr>
      <th width="50%">Full workspace</th>
      <th width="50%">Minimal workspace</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-light.png">
          <img src="resources/screenshots/desktop-light.png" alt="Flectar Mail full desktop workspace" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-minimal-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-minimal-light.png">
          <img src="resources/screenshots/desktop-minimal-light.png" alt="Flectar Mail minimal desktop workspace" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### Tabs, conversations, and profiles

<table>
  <thead>
    <tr>
      <th width="33.33%">Tabs</th>
      <th width="33.33%">Conversation</th>
      <th width="33.33%">Profile colors</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-tabs-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-tabs-light.png">
          <img src="resources/screenshots/desktop-tabs-light.png" alt="Flectar Mail with tabs for several conversations, the calendar, contacts, and files" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-thread-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-thread-light.png">
          <img src="resources/screenshots/desktop-thread-light.png" alt="Flectar Mail conversation with incoming and replied messages" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-profiles-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-profiles-light.png">
          <img src="resources/screenshots/desktop-profiles-light.png" alt="Flectar Mail unified inbox with purple and orange profile color markers" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### Color palettes

<table>
  <thead>
    <tr>
      <th width="25%">Teal</th>
      <th width="25%">Green</th>
      <th width="25%">Purple</th>
      <th width="25%">Custom</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-teal-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-teal-light.png">
          <img src="resources/screenshots/desktop-teal-light.png" alt="Flectar Mail teal palette" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-green-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-green-light.png">
          <img src="resources/screenshots/desktop-green-light.png" alt="Flectar Mail green palette" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-purple-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-purple-light.png">
          <img src="resources/screenshots/desktop-purple-light.png" alt="Flectar Mail purple palette" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-light.png">
          <img src="resources/screenshots/desktop-light.png" alt="Flectar Mail custom palette" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### Frameless window

<table>
  <tbody>
    <tr>
      <th width="50%">macOS</th>
      <th width="50%">Windows</th>
    </tr>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/frameless/macos-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/frameless/macos-light.png">
          <img src="resources/screenshots/frameless/macos-light.png" alt="Flectar Mail frameless window on macOS" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/frameless/windows-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/frameless/windows-light.png">
          <img src="resources/screenshots/frameless/windows-light.png" alt="Flectar Mail frameless window on Windows" width="100%">
        </picture>
      </td>
    </tr>
    <tr>
      <th width="50%">Linux (GNOME)</th>
      <th width="50%">Linux (KDE)</th>
    </tr>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/frameless/linux-gnome-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/frameless/linux-gnome-light.png">
          <img src="resources/screenshots/frameless/linux-gnome-light.png" alt="Flectar Mail frameless window on GNOME" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/frameless/linux-kde-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/frameless/linux-kde-light.png">
          <img src="resources/screenshots/frameless/linux-kde-light.png" alt="Flectar Mail frameless window on KDE Plasma" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### Calendar, contacts, and files

<table>
  <thead>
    <tr>
      <th width="33.33%">Calendar</th>
      <th width="33.33%">Contacts</th>
      <th width="33.33%">Files (WebDAV/JMAP)</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-calendar-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-calendar-light.png">
          <img src="resources/screenshots/desktop-calendar-light.png" alt="Flectar Mail calendar" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-contacts-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-contacts-light.png">
          <img src="resources/screenshots/desktop-contacts-light.png" alt="Flectar Mail contacts" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="resources/screenshots/desktop-files-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="resources/screenshots/desktop-files-light.png">
          <img src="resources/screenshots/desktop-files-light.png" alt="Flectar Mail files" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### Made for smaller screens

| Light | Dark |
| --- | --- |
| ![Flectar Mail mobile inbox in light mode](resources/screenshots/mobile-light.png) | ![Flectar Mail mobile inbox in dark mode](resources/screenshots/mobile-dark.png) |

## 🧪 Experimental HTML rendering

> [!WARNING]
> HTML email rendering is currently the most experimental part of Flectar Mail.
> Some messages, especially those with complex or unusual markup and CSS, may
> not render correctly yet.

Flectar Mail renders email with [Blitz](https://github.com/DioxusLabs/blitz), a
Rust HTML/CSS renderer from the Dioxus team, instead of embedding a browser or
WebView. If a message renders incorrectly, please
[report it](https://github.com/flectar/mail/issues). Read more about
[the renderer and the CPU and GPU options](docs/features.md#html-rendering).

## 📥 Get Flectar Mail

Flectar Mail is in development and not yet stable. Preview builds are on
[GitHub Releases](https://github.com/flectar/mail/releases/latest) and
[Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail).

<p>
  <a href="https://play.google.com/store/apps/details?id=com.flectar.mail"><img src="resources/badges/google-play.svg" height="56" alt="Get it on Google Play"></a>
  <a href="https://snapcraft.io/flectar-mail"><img src="resources/badges/snap-store.svg" height="56" alt="Get it from the Snap Store"></a>
</p>

> [!WARNING]
> **Google OAuth verification requires an annual CASA security assessment.**
> Flectar is a community open-source project, so completing this assessment
> depends on sponsor support. Until the required verification is funded and
> complete, a stable release with Gmail OAuth configured by default will not be
> possible. If you want to help make built-in Gmail sign-in available, please
> [sponsor Flectar](https://github.com/sponsors/flectar).

| Platform | Download | Notes |
| --- | --- | --- |
| Linux x64 and arm64 | AppImage, Debian/Ubuntu `.deb`, Fedora/openSUSE/RHEL 10 `.rpm`, a Flatpak bundle, the [snap](https://snapcraft.io/flectar-mail), or [Homebrew](https://formulae.brew.sh/cask/flectar-mail) | Needs a Secret Service keyring. The Flatpak is a sideloaded preview, not on Flathub yet. |
| Windows x64 and arm64 | Setup `.exe` or ZIP | Unsigned previews |
| macOS 14+ (Apple silicon or Intel) | DMG, application ZIP, or [Homebrew](https://formulae.brew.sh/cask/flectar-mail) | Signed with a Developer ID and notarized by Apple |
| Android 8.0+ (arm64) | [Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail) or signed APK | Previews, stable releases and Google Play share one app identity. |
| iOS 17+ (iPhone and iPad) | Unsigned `.ipa` | Sideload it with AltStore, SideStore, or Sideloadly and your Apple ID. |
| HarmonyOS and OpenHarmony | [Community port](platform/ohos/README.md) by [springmin](https://github.com/springmin) | Not part of GitHub releases; build it from source. |

Starting with 0.1.0-beta.2, downloads from GitHub Releases and Google Play
sign in to Outlook and Microsoft 365 with Flectar Mail's own Microsoft app
registration. Microsoft hasn't verified Flectar as the publisher yet, so its
sign-in page marks the app as unverified, and a work or school account may need
an administrator to approve the app first, as the
[installation guide](docs/install.md#signing-in-to-gmail-and-outlook) explains.

When Google sign-in isn't configured, **Use a Gmail app password** on the
welcome screen and **Add Gmail** in Settings → Accounts ask for an app password
instead. Google requires 2-Step Verification for
[app passwords](https://support.google.com/accounts/answer/185833).
Use **Sign-in settings**, on the welcome screen or in Settings → Accounts, to
add your own Google or Microsoft app registration, or **Connect another
provider** for IMAP, POP3 or JMAP.
On Android, Gmail sign-in through your own Google project needs a copy of
the app signed with your own key, as the
[installation guide](docs/install.md#using-your-own-google-cloud-project) describes.

The [installation guide](docs/install.md) covers install commands, the Linux
keyring and desktop portal, Flatpak and RPM notes, verifying downloads, Android
signing, iOS sideloading, and building from source with
`cargo run --bin flectar-mail`.

## 🤝 Get involved

| Topic | Details |
| --- | --- |
| 🌍 **Translate** | Translate the app, improve a translation, or review strings on [Weblate](https://translate.flectar.com/), with no programming or GitHub experience required. Translations reach this repository as pull requests, with GitHub attribution for contributors. README translations live here; see [Contributing translations](CONTRIBUTING.md#translations). |
| ♿ **Accessibility** | Keyboard navigation, light and dark themes, and flexible layouts, with work ongoing. [ACCESSIBILITY.md](ACCESSIBILITY.md) covers current features, testing limitations, and how to report a barrier. |
| 🔒 **Security** | Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md), and keep their details out of public issues. |
| 🌐 **Open source** | One open-source application with no separate community edition, licensed under the [GNU Affero General Public License v3](LICENSE), with [additional permissions](LICENSING.md#additional-permissions) for Apple's App Store and Slint. The [licensing overview](LICENSING.md) has the practical details. |
| 🛠️ **Contribute** | [CONTRIBUTING.md](CONTRIBUTING.md) explains how to help shape the project. |
| 💬 **Chat** | Ask questions, share ideas, and talk with the developers and the community on [Discord](https://discord.gg/Jk5TUhwdUx). |

## 🫡 Acknowledgements

Flectar Mail is made possible by the work of these projects and their
contributors:

- [Slint](https://slint.dev/), the native UI toolkit that powers the Flectar
  Mail interface.
- [Blitz](https://github.com/DioxusLabs/blitz), the Rust HTML/CSS renderer from
  the Dioxus team that powers the email reading experience.

---
