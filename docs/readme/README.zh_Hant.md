<div align="center">
  <img src="../../resources/app-icon/flectar-mail-masked.png" width="88" alt="Flectar Mail 標誌">
  <h1 align="center">
    Flectar Mail
  </h1>
  <p>
    <a href="../../README.md">English</a> · <a href="README.es.md">Español</a> · <a href="README.de.md">Deutsch</a> ·
    <a href="README.fr.md">Français</a> · <a href="README.pt_BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> ·
    <a href="README.hi.md">हिन्दी</a> · <a href="README.ar.md">العربية</a> · <a href="README.zh_Hans.md">简体中文</a> · <strong>繁體中文</strong>
  </p>
  <div align="center">
    <h3>電子郵件，重拾迅捷</h3>
    <p>從底層開始，專為速度打造。Flectar Mail 提供原生效能、瞬間啟動，閒置時私有記憶體僅約 20 MB。</p>
  </div>
  <p>
    <a href="https://flectar.com">官方網站</a> ·
    <a href="#-取得-flectar-mail">下載</a> ·
    <a href="https://github.com/flectar/mail/issues">回報問題</a> ·
    <a href="../../CONTRIBUTING.md">參與貢獻</a>
  </p>
  <p>
    <a href="../../LICENSE"><img src="https://img.shields.io/github/license/flectar/mail?style=flat&label=license&color=2563eb" alt="授權條款：AGPL-3.0"></a>
    <a href="https://github.com/flectar/mail/releases"><img src="https://img.shields.io/github/downloads/flectar/mail/total?style=flat&label=downloads&color=16a34a" alt="各版本累計下載量"></a>
    <a href="https://github.com/flectar/mail/releases"><img src="https://img.shields.io/github/v/release/flectar/mail?display_name=tag&include_prereleases&sort=semver&style=flat&label=release&color=0ea5e9" alt="最新版本"></a>
    <a href="https://translate.flectar.com/engage/flectar-mail/"><img src="https://translate.flectar.com/widget/flectar-mail/svg-badge.svg" alt="翻譯進度"></a>
    <a href="https://discord.gg/Jk5TUhwdUx"><img src="https://img.shields.io/badge/chat-Discord-5865f2?style=flat&logo=discord&labelColor=white" alt="Discord 聊天室"></a>
  </p>
  <p>
    <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/language-Rust%201.95%2B-dea584?style=flat" alt="開發語言：Rust 1.95+"></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-475569?style=flat" alt="支援平台：Windows、macOS、Linux、Android、iOS">
  </p>
</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-light.png">
  <img src="../../resources/screenshots/desktop-light.png" alt="macOS 上的 Flectar Mail 整合收件匣與郵件檢視">
</picture>

Flectar Mail 是一款輕量級的原生用戶端，將您的電子郵件、行事曆與聯絡人整合於一處。它專為瞬間開啟與始終流暢的體驗而設計，記憶體佔用量僅為常見網頁版郵件用戶端的一小部分。

## 🎨 外觀風格

Flectar Mail 擁有自己的預設風格，即上圖與本頁其他圖片中呈現的樣貌。在 Omarchy 上，它可以跟隨系統佈景主題，只需在[外觀設定](../features.md#appearance)中的**風格**選項切換即可。它也可以依照 Windows 11、Android 或 Apple 系統的設計來建構，並採用對應系統的字型、圖示與視窗樣式。這三種目前僅為[建構選項](../design-system.md#looks)，尚未包含在釋出下載版本中。

<table>
  <thead>
    <tr>
      <th width="50%">Windows 風格</th>
      <th width="50%">Material 風格</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/windows-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/windows-light.png">
          <img src="../../resources/screenshots/looks/windows-light.png" alt="Windows 風格的 Flectar Mail，採用 Windows 11 的 Mica 材質" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/material-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/material-light.png">
          <img src="../../resources/screenshots/looks/material-light.png" alt="Material 風格的 Flectar Mail" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <thead>
    <tr>
      <th width="50%">Apple 風格</th>
      <th width="50%">Omarchy</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/apple-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/apple-light.png">
          <img src="../../resources/screenshots/looks/apple-light.png" alt="macOS 上 Apple 風格的 Flectar Mail" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/omarchy-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/omarchy-light.png">
          <img src="../../resources/screenshots/looks/omarchy-light.png" alt="採用 Omarchy 佈景主題配色的 Flectar Mail" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <thead>
    <tr>
      <th width="33.33%">手機上的 Flectar Mail 自有風格</th>
      <th width="33.33%">手機上的 Material 風格</th>
      <th width="33.33%">手機上的 Apple 風格</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/mobile-light.png">
          <img src="../../resources/screenshots/mobile-light.png" alt="手機上自有風格的 Flectar Mail" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/material-mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/material-mobile-light.png">
          <img src="../../resources/screenshots/looks/material-mobile-light.png" alt="手機上 Material 風格的 Flectar Mail" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/looks/apple-mobile-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/looks/apple-mobile-light.png">
          <img src="../../resources/screenshots/looks/apple-mobile-light.png" alt="手機上 Apple 風格的 Flectar Mail" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

## ❓ 為什麼選擇 Flectar Mail？

| 優勢 | 說明 |
| --- | --- |
| **從第一次點擊起就快** | 原生介面與本機優先的資料管線，讓您無需等待瀏覽器執行階段即可直接進入收件匣。 |
| **閒置時私有記憶體約 20 MB** | 計入程式碼與函式庫約為 110 MB；處理同一個信箱時，私有記憶體約為 Thunderbird 的十二分之一。詳見[效能](#-效能)。 |
| **所有內容集中一處** | 在郵件、行事曆與聯絡人之間無縫切換，無需拼湊多個彼此獨立的應用程式。 |
| **生來支援離線** | 信箱與行事曆皆儲存於本機，因此已同步的資料在沒有網路連線時依然可使用。 |
| **相容於您的各類帳號** | 可連線至 Gmail、Outlook 與 Microsoft 365，也支援標準的 IMAP、POP3、SMTP、JMAP、CalDAV 與 CardDAV 服務。 |
| **注重隱私的預設設定** | 遠端圖片在您允許之前會遭到攔截，因此追蹤像素無法回報您閱讀郵件的時間。 |
| **以架構保障安全** | 郵件內容絕不會在 WebView 中開啟。郵件的 HTML 與 CSS 由 Rust 原生管線渲染，不執行郵件中的指令碼，藉此消除內嵌瀏覽器的攻擊面。 |
| **實驗性的 Rust 渲染器** | 不仰賴瀏覽器引擎來渲染郵件是一項全新的嘗試。相容性仍在持續改善中，結構複雜的郵件目前可能無法正確渲染。 |
| **適配各種螢幕** | 寬敞的桌面版面與極簡桌面版面，與觸控友善的精簡介面提供一致的操作體驗。 |
| **原生且開源** | 完全以 Rust 從底層建構，並非套在視窗裡的瀏覽器，並依 AGPLv3 條款釋出。 |

## ⚡ 效能

| 閒置時（同一信箱） | 私有記憶體 | 含程式碼與函式庫（PSS） | 郵件渲染方式 |
| --- | ---: | ---: | --- |
| **Flectar Mail** | **18.2 – 18.3 MiB** | **102.9 – 102.9 MiB** | Blitz |
| Geary 46 | 126.1 – 126.2 MiB (+592%) | 309.6 – 311.4 MiB (+202%) | WebKitGTK |
| Evolution 3.56 | 191.0 – 192.2 MiB (+952%) | 395.0 – 395.9 MiB (+284%) | WebKitGTK |
| Thunderbird 159 | 244.1 – 248.1 MiB (+1,251%) | 424.4 – 427.1 MiB (+314%) | Gecko |
| Betterbird 153 | 243.9 – 247.8 MiB (+1,249%) | 411.9 – 419.7 MiB (+304%) | Gecko |
| Mailspring 1.26 | 311.4 – 314.9 MiB (+1,619%) | 551.1 – 551.7 MiB (+436%) | Chromium |
| Aerion 0.3.6 | 421.9 – 437.3 MiB (+2,258%) | 660.4 – 678.0 MiB (+550%) | WebKitGTK |

以上數據在 Linux 上測得：一個 IMAP 帳號（860 封郵件），開啟收件匣並顯示一封 HTML 電子報，採用預設的 CPU 渲染器，於啟動 60 秒後採樣。每個區間涵蓋兩次測量，百分比表示該應用程式比 Flectar Mail 多佔用多少記憶體（依兩次測量的平均值計算）。每個應用程式啟動的所有處理程序皆計入其中。私有記憶體即 Windows 工作管理員中 **記憶體** 一欄顯示的數值。在 Windows 上，使用 7 個真實帳號、約 69,000 封未讀郵件時，工作管理員在視窗開啟時顯示 37.8 MiB，關閉至系統匣後為 4.2 MiB。詳見[我們的測量方法及自行驗證方式](../performance.md)。

### 與其他用戶端比較

| 郵件用戶端 | 介面 | 郵件渲染方式 | 平台 |
| --- | --- | --- | --- |
| **Flectar Mail** | 原生 Rust 應用程式 | Blitz（Rust HTML/CSS 渲染器），不使用 WebView | Windows、macOS、Linux、Android、iOS（側載） |
| Thunderbird | 基於 Gecko 的桌面應用程式 | Gecko | Windows、macOS、Linux、Android |
| Outlook for Windows | 含網頁介面的 Windows 應用程式 | Microsoft Edge WebView2 | Windows |
| Spark | Electron 應用程式 | Chromium | macOS、Windows、iOS、Android |
| Aerion | 採用 Wails 網頁介面的 Go 應用程式 | 系統 WebView | Linux、macOS、Windows |
| 瀏覽器分頁中的 Gmail | 網頁應用程式 | Chrome 或其他瀏覽器 | 網頁版 |

## ✨ 功能

| 功能 | 說明 |
| --- | --- |
| [對話串](../features.md#conversation-threads) | 依時間順序群組顯示回覆，並支援完整的鍵盤導覽。此功能可以關閉。 |
| [分頁](../features.md#tabs) | 瀏覽器式分頁，會記住各自的位置；桌面端支援快捷鍵，手機上則提供分頁切換器。 |
| [設定檔與帳號顏色](../features.md#profiles-and-account-colors) | 將帳號歸入「工作」、「個人」等設定檔，並為每封郵件標上顏色。 |
| [外觀](../features.md#appearance) | 完整或極簡版面配置、淺色或深色佈景主題、強調色、寄件者頭像以及應用程式圖示顏色。 |
| [無邊框視窗](../features.md#frameless-window) | 視窗控制按鈕位於工具列中，並保留各平台的原生行為。 |
| [行事曆、聯絡人與檔案](../features.md#calendar-contacts-and-files) | CalDAV 與 CardDAV 同步、JMAP 與 WebDAV 檔案、附件搜尋、離線檔案與檔案預覽。 |
| [簽名檔與 OpenPGP](../features.md#signatures-and-openpgp) | 具名簽名檔，以及桌面端透過 GnuPG 實現的 OpenPGP/MIME 簽章與加密。 |
| [儲存空間與備份](../features.md#storage-and-backups) | 依類型顯示的空間佔用量、資料庫快照、帳號備份以及 POP3 伺服器保留規則。 |
| [匯入帳號與郵件](../features.md#importing-accounts-and-mail) | 支援 Thunderbird、K-9 Mail、mbox、`.eml`、Outlook `.msg`、maildir、Apple Mail 以及 ZIP 封存檔。 |
| [HTML 渲染](../features.md#html-rendering) | 使用以 Rust 編寫的 Blitz 渲染郵件 HTML，可在 CPU 或 GPU 上執行。 |

### 完整與極簡工作區

<table>
  <thead>
    <tr>
      <th width="50%">完整工作區</th>
      <th width="50%">極簡工作區</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-light.png">
          <img src="../../resources/screenshots/desktop-light.png" alt="Flectar Mail 完整桌面工作區" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-minimal-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-minimal-light.png">
          <img src="../../resources/screenshots/desktop-minimal-light.png" alt="Flectar Mail 極簡桌面工作區" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### 分頁、對話串與設定檔

<table>
  <thead>
    <tr>
      <th width="33.33%">分頁</th>
      <th width="33.33%">對話串</th>
      <th width="33.33%">設定檔顏色</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-tabs-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-tabs-light.png">
          <img src="../../resources/screenshots/desktop-tabs-light.png" alt="Flectar Mail 開啟了多個對話串、行事曆、聯絡人與檔案分頁" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-thread-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-thread-light.png">
          <img src="../../resources/screenshots/desktop-thread-light.png" alt="Flectar Mail 對話串，包含收到的郵件與回覆" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-profiles-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-profiles-light.png">
          <img src="../../resources/screenshots/desktop-profiles-light.png" alt="Flectar Mail 整合收件匣，帶有紫色與橘色設定檔色標" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### 強調色

<table>
  <thead>
    <tr>
      <th width="25%">青綠</th>
      <th width="25%">綠色</th>
      <th width="25%">紫色</th>
      <th width="25%">自訂</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-teal-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-teal-light.png">
          <img src="../../resources/screenshots/desktop-teal-light.png" alt="Flectar Mail 青綠強調色" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-green-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-green-light.png">
          <img src="../../resources/screenshots/desktop-green-light.png" alt="Flectar Mail 綠色強調色" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-purple-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-purple-light.png">
          <img src="../../resources/screenshots/desktop-purple-light.png" alt="Flectar Mail 紫色強調色" width="100%">
        </picture>
      </td>
      <td width="25%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-light.png">
          <img src="../../resources/screenshots/desktop-light.png" alt="Flectar Mail 自訂強調色" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### 無邊框視窗

<table>
  <tbody>
    <tr>
      <th width="50%">macOS</th>
      <th width="50%">Windows</th>
    </tr>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/frameless/macos-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/frameless/macos-light.png">
          <img src="../../resources/screenshots/frameless/macos-light.png" alt="macOS 上的 Flectar Mail 無邊框視窗" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/frameless/windows-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/frameless/windows-light.png">
          <img src="../../resources/screenshots/frameless/windows-light.png" alt="Windows 上的 Flectar Mail 無邊框視窗" width="100%">
        </picture>
      </td>
    </tr>
    <tr>
      <th width="50%">Linux（GNOME）</th>
      <th width="50%">Linux（KDE）</th>
    </tr>
    <tr>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/frameless/linux-gnome-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/frameless/linux-gnome-light.png">
          <img src="../../resources/screenshots/frameless/linux-gnome-light.png" alt="GNOME 上的 Flectar Mail 無邊框視窗" width="100%">
        </picture>
      </td>
      <td width="50%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/frameless/linux-kde-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/frameless/linux-kde-light.png">
          <img src="../../resources/screenshots/frameless/linux-kde-light.png" alt="KDE Plasma 上的 Flectar Mail 無邊框視窗" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### 行事曆、聯絡人與檔案

<table>
  <thead>
    <tr>
      <th width="33.33%">行事曆</th>
      <th width="33.33%">聯絡人</th>
      <th width="33.33%">檔案（WebDAV/JMAP）</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-calendar-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-calendar-light.png">
          <img src="../../resources/screenshots/desktop-calendar-light.png" alt="Flectar Mail 行事曆" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-contacts-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-contacts-light.png">
          <img src="../../resources/screenshots/desktop-contacts-light.png" alt="Flectar Mail 聯絡人" width="100%">
        </picture>
      </td>
      <td width="33.33%">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="../../resources/screenshots/desktop-files-dark.png">
          <source media="(prefers-color-scheme: light)" srcset="../../resources/screenshots/desktop-files-light.png">
          <img src="../../resources/screenshots/desktop-files-light.png" alt="Flectar Mail 檔案" width="100%">
        </picture>
      </td>
    </tr>
  </tbody>
</table>

### 專為小螢幕設計

| 淺色 | 深色 |
| --- | --- |
| ![Flectar Mail 淺色模式下的行動端收件匣](../../resources/screenshots/mobile-light.png) | ![Flectar Mail 深色模式下的行動端收件匣](../../resources/screenshots/mobile-dark.png) |

## 🧪 實驗性的 HTML 渲染

> [!WARNING]
> HTML 郵件渲染目前是 Flectar Mail 中最具實驗性的部分。部分郵件，尤其是標記與 CSS 複雜或特殊的郵件，可能仍無法正確渲染。

Flectar Mail 使用 [Blitz](https://github.com/DioxusLabs/blitz)——Dioxus 團隊開發的 Rust HTML/CSS 渲染器——來渲染郵件，而不是內嵌瀏覽器或 WebView。如果某封郵件渲染有誤，請[回報問題](https://github.com/flectar/mail/issues)。深入瞭解[渲染器以及 CPU 與 GPU 選項](../features.md#html-rendering)。

## 📥 取得 Flectar Mail

Flectar Mail 目前仍在開發中，尚未達到穩定版。預覽建置版本發布於 [GitHub Releases](https://github.com/flectar/mail/releases/latest) 與 [Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail)。

<p>
  <a href="https://play.google.com/store/apps/details?id=com.flectar.mail"><img src="../../resources/badges/google-play.svg" height="56" alt="立即下載 Google Play"></a>
</p>

> [!WARNING]
> **Google OAuth 驗證需要每年進行一次 CASA 安全評估。** Flectar 是社群開源專案，因此能否完成該項評估取決於贊助支持。在所需的驗證獲得資金並完成之前，無法推出預設內建 Gmail OAuth 的穩定版本。如果您希望協助實現內建的 Gmail 登入，請[贊助 Flectar](https://github.com/sponsors/flectar)。

| 平台 | 下載 | 說明 |
| --- | --- | --- |
| Linux x64 與 arm64 | AppImage、Debian/Ubuntu `.deb`、Fedora/openSUSE/RHEL 10 `.rpm` 或 Flatpak 套件 | 需要支援 Secret Service 的金鑰圈。Flatpak 為側載預覽版，尚未上架 Flathub。 |
| Windows x64 與 arm64 | 安裝程式 `.exe` 或 ZIP | 預覽版未經簽章 |
| macOS 14+（Apple 晶片或 Intel） | DMG 或應用程式 ZIP | 採用臨時簽章（ad-hoc），未經公證 |
| Android 8.0+（arm64） | [Google Play](https://play.google.com/store/apps/details?id=com.flectar.mail) 或已簽章的 APK | 預覽版、穩定版與 Google Play 版本共用同一個應用程式身分。 |
| iOS 17+（iPhone 與 iPad） | 未簽章的 `.ipa` | 使用 AltStore、SideStore 或 Sideloadly 以您的 Apple ID 側載安裝。 |
| HarmonyOS 與 OpenHarmony | 由 [springmin](https://github.com/springmin) 維護的[社群移植版](../../platform/ohos/README.md) | 不包含在 GitHub 釋出版本中，需從原始碼建構。 |

自 0.1.0-beta.2 起，GitHub Releases 與 Google Play 上的下載版本會使用 Flectar Mail 自己的 Microsoft 應用程式註冊來登入 Outlook 與 Microsoft 365。Microsoft 尚未將 Flectar 驗證為發布者，因此其登入頁面會將應用程式標記為未驗證；工作或學校帳號可能需要先由管理員核准該應用程式，詳見[安裝指南](../install.md#signing-in-to-gmail-and-outlook)。

Gmail 以及未包含 Flectar Mail 註冊資訊的建構版本中的 Outlook，需要您自己的應用程式金鑰。可使用歡迎畫面上的**登入設定**齒輪，新增您自己的 Google 或 Microsoft 應用程式註冊資訊，或連線 IMAP、POP3 或 JMAP 帳號。在 Android 上，若要透過您自己的 Google 專案登入 Gmail，需要使用您自己的金鑰簽章的應用程式副本，詳見[安裝指南](../install.md#using-your-own-google-cloud-project)。

[安裝指南](../install.md)介紹了安裝指令、Linux 金鑰圈與桌面入口（Portal）、Flatpak 與 RPM 注意事項、下載校驗、Android 簽章、iOS 側載，以及如何使用 `cargo run --bin flectar-mail` 從原始碼建構。

## 🤝 參與專案

| 主題 | 說明 |
| --- | --- |
| 🌍 **翻譯** | 在 [Weblate](https://translate.flectar.com/) 上翻譯應用程式、改善現有譯文或參與審校，無需程式設計或 GitHub 使用經驗。譯文會以 Pull Request 的形式提交到本儲存庫，貢獻者可在 GitHub 上獲得署名。README 譯文在本儲存庫中維護，詳見[翻譯貢獻指南](../../CONTRIBUTING.md#translations)。 |
| ♿ **無障礙** | 提供鍵盤導覽、淺色與深色佈景主題以及彈性的版面配置，無障礙支援仍在持續改善中。有關現有功能、測試限制以及如何回報使用障礙，請參閱 [ACCESSIBILITY.md](../../ACCESSIBILITY.md)。 |
| 🔒 **安全** | 如需私下回報安全漏洞，請遵循 [SECURITY.md](../../SECURITY.md)。請勿在公開的問題回報中揭露漏洞細節。 |
| 🌐 **開源** | Flectar Mail 只有一個開源版本，沒有另外區分的社群版，採用 [GNU Affero 通用公共授權條款 v3](../../LICENSE) 授權。實際細節請閱讀[授權說明](../../LICENSING.md)。 |
| 🛠️ **參與貢獻** | 如需參與專案建設，請參閱 [CONTRIBUTING.md](../../CONTRIBUTING.md)。 |
| 💬 **交流** | 在 [Discord](https://discord.gg/Jk5TUhwdUx) 上發問、分享想法，與開發團隊和社群成員互動。 |

## 🫡 致謝

Flectar Mail 的實現離不開以下專案及其貢獻者的付出：

- [Slint](https://slint.dev/)，驅動 Flectar Mail 介面的原生 UI 工具包。
- [Blitz](https://github.com/DioxusLabs/blitz)，Dioxus 團隊開發的 Rust HTML/CSS 渲染器，支撐郵件閱讀體驗。

---
