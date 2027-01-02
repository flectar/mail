# Huawei AppGallery package

Flectar Mail for HarmonyOS phones, tablets and PCs is one package in Huawei's
AppGallery. The **AppGallery package** workflow builds and signs it, and a
person uploads it and submits the release. For these devices AppGallery serves
[mainland China only](https://developer.huawei.com/consumer/cn/doc/app/agc-help-release-app-area-0000002313510997).

## What CI builds

`.github/workflows/appgallery.yml` is started by hand and has two jobs.

1. **Build the package** runs `platform/ohos/scripts/build-hap.sh` with
   `PACKAGE=app` and Huawei's Command Line Tools. It reads the package back
   (`platform/ohos/scripts/check-app.py`) and keeps it unsigned as the
   `flectar-mail-appgallery-unsigned` artifact, beside a copy of the hap inside
   it to test on a device. It sees no signing secret.
2. **Sign the package** waits for approval in the `appgallery` environment,
   which holds the signing key. It compiles nothing and never runs the app. It
   signs the package, verifies the signature and keeps
   `flectar_mail_ohos-signed.app` as the `flectar-mail-appgallery` artifact.

The package's version code is the one Android uses
(`scripts/android-version-code.py`), and AppGallery needs a higher one for each
release.

## One-time setup

Do these steps on your own computer, never on a shared server, and keep every
file outside the checkout. The pages are in
[HarmonyOS 开发者中心](https://developer.huawei.com/consumer/cn/hdc-console).

1. **Ask for the clipboard permission.** Choose the category and the devices
   under **应用管理 > 应用上架 > 应用信息** first, since the form checks both. Then
   open **开发者管理 > ID、证书和Profile > APP ID > ACL权限**, choose Flectar Mail
   and ask for `ohos.permission.READ_PASTEBOARD`. Every PC app may have it.
   Phone and tablet apps may where an
   [open-source framework can't use the system's paste button](https://developer.huawei.com/consumer/cn/doc/harmonyos-guides/restricted-permissions#ohospermissionread_pasteboard),
   which is the case here. Huawei answers within about three working days. The
   reason to give:

   > 符合“应用中使用了开源框架”的场景：Flectar Mail 是用开源框架 Slint 开发的邮件客户端，界面由框架直接绘制在 XComponent 上，无法使用系统的粘贴控件。用户写邮件时，需要把在其他应用中复制的文字和图片粘贴到正文、主题和收件人等输入框。应用只在用户主动粘贴时读取剪贴板，启动时、回到前台时和剪贴板变化时都不读取。读取的内容只插入用户正在编辑的输入框。

2. **Make the signing key and the certificate request.** Any JDK does it:

   ```sh
   keytool -genkeypair -alias appgallery -keyalg EC -groupname secp256r1 \
     -sigalg SHA256withECDSA -dname "C=ES,O=Flectar,OU=Flectar Mail,CN=appgallery" \
     -storetype pkcs12 -keystore appgallery.p12 -validity 9125
   keytool -certreq -alias appgallery -sigalg SHA256withECDSA \
     -storetype pkcs12 -keystore appgallery.p12 -file appgallery.csr
   ```

   Huawei's CertificateTool, at the end of
   [this page](https://developer.huawei.com/consumer/cn/doc/harmonyos-guides/ide-publish-app),
   does the same in a window. Use the alias `appgallery` there too. Huawei wants
   a password of at least eight characters of two kinds. Keep the `.p12`, the
   `.csr` and the password in your password manager.

3. **Get the release certificate.** Under **证书**, choose **新增证书**, the type
   **发布证书** and the `.csr`, and download the `.cer`. An account can have three,
   and each is valid for three years.

4. **Get the release profile** once the permission is approved, since a profile
   carries only what was granted before it. Under **Profile**, choose **添加**,
   Flectar Mail, the type **发布** and the certificate, tick
   **受限ACL权限（HarmonyOS API9及以上）**, and download the `.p7b`.
   Check the downloaded file with
   `python3 platform/ohos/scripts/profile-info.py <profile.p7b> --require-pasteboard`;
   `build-hap.sh` also refuses a release build whose profile lacks
   `ohos.permission.READ_PASTEBOARD`.

5. **Store Huawei's tools where the workflow can read them.** Huawei gives the
   Command Line Tools only to signed-in developers, and they may not be passed
   on, so they go into a private repository. Download **Command Line Tools for
   Linux** 26.0.0.865 from
   [Huawei](https://developer.huawei.com/consumer/cn/download/command-line-tools-for-hmos)
   and compare its SHA-256 with the one in
   `platform/ohos/scripts/fetch-tools.sh`. A release on GitHub takes files of up
   to 2 GB, so split the zip and attach the parts to a release named after the
   version:

   ```sh
   split -b 1900m commandline-tools-linux-x64-26.0.0.865.zip tools.part-
   gh release create 26.0.0.865 tools.part-* --repo OWNER/PRIVATE-REPOSITORY \
     --title 26.0.0.865 --notes "Huawei's Command Line Tools for Linux"
   ```

   Then create a
   [fine-grained token](https://github.com/settings/personal-access-tokens/new)
   for that repository alone, with read access to **Contents** and nothing else.

6. **Tell GitHub.** In this repository's **Settings > Environments**, create
   `appgallery` with yourself as required reviewer, for the branch `main` and
   tags `v*`. Its secrets:

   | Secret | What it holds |
   | --- | --- |
   | `FLECTAR_APPGALLERY_KEYSTORE_BASE64` | The `.p12`, in Base64 |
   | `FLECTAR_APPGALLERY_KEYSTORE_PASSWORD` | Its password |
   | `FLECTAR_APPGALLERY_CERTIFICATE_BASE64` | The `.cer`, in Base64 |
   | `FLECTAR_APPGALLERY_PROFILE_BASE64` | The `.p7b`, in Base64 |

   The build job has to read the tools as well, so the token is a repository
   secret, `FLECTAR_HARMONYOS_TOOLS_TOKEN`, and the private repository's
   `OWNER/NAME` is a repository variable, `FLECTAR_HARMONYOS_TOOLS_REPOSITORY`.

A lost key isn't the end of the app. A new key, certificate and profile for the
same app sign its updates just as well
([certificate FAQ](https://developer.huawei.com/consumer/cn/doc/app/agc-help-cert-faq-0000002329508280)).
Never make the app anew, since that gives it another APP ID.

## Submitting a release

1. Check that Weblate has every Simplified Chinese text and that its pull
   request is merged. The listing is in Chinese, so the app has to be as well.
2. Run **AppGallery package** on the release's tag, and approve the signing job.
3. Upload `flectar_mail_ohos-signed.app` under **应用上架 > 软件包管理 > 上传**, for
   **测试和正式上架**. When the package is **已达标**, start **上架自检**, which tries it
   on Huawei's phones and says what a reviewer might refuse.
4. Try the same signed package on a phone, a folding phone, a tablet and a PC. A
   later release can support more kinds of devices, but it can't drop one. Look
   that **设置** has no AI pages and **翻译** there doesn't list Google Translate,
   since no check reads that from the package.
   - [Cloud devices](https://developer.huawei.com/consumer/cn/doc/app/agc-help-clouddebug-introduction-0000002254916514)
     are real phones, tablets and folding PCs shown in the browser. Under
     **质量和运维 > 云调试 > 单机调试**, pick one marked **惠** with API 23 or later
     and upload the package under **应用 > 本地上传**. Each account has 360 free
     minutes a day. Record the video the form asks for there too.
   - [AppTest](https://developer.huawei.com/consumer/cn/doc/app/agc-help-apptest-create-internalgroup-0000002486254204)
     brings the package to the devices of people in the team, a PC for example.
     Put them in an internal group under **分发 > 应用测试 > 测试用户**, then create a
     test version for that group. Internal groups need no review.
   - A device on a cable takes the hap from the unsigned artifact, signed with a
     debug profile that lists the device
     (`SIGN_ONLY=1` in [the port's README](../platform/ohos/README.md)).
5. Fill in the version under **版本信息** with the answers below, and submit it.

## The form

Under **应用信息**:

| Field | Answer |
| --- | --- |
| 应用分类标签 | 商务, with the main tag 邮箱 and the second tag 日历. Chat and communication categories need a security assessment and a telecom license. |
| 支持设备 | Phone, tablet and PC/2-in-1 |
| 开发者服务信息 | The website <https://flectar.com/mail/>, the support address hello@flectar.com, and 设置 > 关于 > 联系我们 as the way to write to us from the app |

Under **版本信息**:

| Field | Answer |
| --- | --- |
| 软件版本 | The uploaded package, **不加密**. The source is public, and the app starts faster that way. |
| 发布国家或地区 | Mainland China |
| 应用内资费 | None. The app sells nothing on HarmonyOS. |
| 内容分级 | Choose the category first, since the result stays at 18+ without one. Mail lets people write to each other, so answer yes where the questions ask about that. The app isn't only for children. |
| 应用隐私说明 | For the clipboard, the reason the package already gives, and a video (H.264) of text and a picture being pasted into a message |
| 隐私声明 | <https://flectar.com/zh-hans/mail/privacy/> for both links |
| 隐私标签 | **是**. Choose 应用功能 and 跨境传输, each with 用户标识符, 其他设备标识符 and IP地址. Only the optional Flectar Mail Sync sends us anything, and its server is in the EU. |
| AI功能声明 | **不涉及** |
| 版权信息 | Nothing. A software copyright certificate [isn't required](https://developer.huawei.com/consumer/cn/doc/app/80301). If the form still asks for one, send Huawei's support (互动中心) that page. |
| 备案信息 | Tick **您的APP服务器不在中国大陆**. Mail goes straight to the user's own mail service. |
| 应用审核信息 | Tick **需要登录进行审核** and give the mailbox made for store reviews, with its password. Its servers have to be reachable from mainland China. |

## Store listing

The listing is in Simplified Chinese. The texts name standards and no mail
service, since another company's brand in them needs
[its permission](https://developer.huawei.com/consumer/cn/doc/app/50106).
Superlatives and words like beta are refused too.

**应用名称:** Flectar Mail

**一句话简介** (up to 17 characters):

> 轻快的邮件、日历和联系人应用

**应用介绍:**

> Flectar Mail 把邮件、日历和联系人放进同一个应用，手机、平板和电脑都能使用。邮件保存在您的设备上，没有网络时也能阅读和搜索。
>
> 所有账户，一个收件箱
> • 在统一收件箱中查看全部账户的邮件，往来邮件按会话归在一起
> • 支持使用 IMAP、POP3、SMTP 或 JMAP 的邮箱，以及 CalDAV 日历和 CardDAV 联系人
> • 添加账户时自动查找服务器设置，也可以手动填写
> • 部分邮箱需要先在其网页版中开启 IMAP，再使用授权码登录
>
> 写信与整理
> • 带格式的编辑器，可以插入图片和附件，支持签名和邮件模板
> • 撤回发送，发出后几秒内可以反悔
> • 延后邮件，到时间后重新回到收件箱顶部；无人回复时提醒您
> • 用规则自动整理邮件，屏蔽发件人，取消订阅邮件列表
> • 新邮件通知，可以只提醒重要邮件
> • 使用您选择的服务翻译邮件
>
> 日历与联系人
> • 月视图和日程视图，平板和电脑上还有周视图
> • 直接在邮件中接受或拒绝会议邀请
>
> 注重隐私
> • 默认拦截远程图片，发件人无法借此得知您是否读了邮件
> • 邮件由应用自带的引擎显示，不使用网页组件，也不运行邮件中的脚本
> • 没有广告，也不需要注册 Flectar 账户
> • 收发邮件时，应用直接连接您的邮箱服务器
>
> 适合每种屏幕
> • 在手机上左右滑动即可归档或标记邮件，滑动操作可以自行设置
> • 在平板和电脑上，邮件列表与正文并排显示，并支持标签页和键盘快捷键
> • 浅色和深色模式
>
> Flectar Mail 是开源软件，采用 GNU AGPL 3.0 许可证。源代码：https://github.com/flectar/mail
> 问题与建议：hello@flectar.com

**新版本特性:**

> 首个版本。

**备注** for the reviewer, with the servers of the mailbox filled in:

> Flectar Mail 是通用邮件客户端，没有自己的账号体系，添加邮箱后才能使用。请使用上面的测试邮箱：
> 1. 同意隐私政策后，点按“连接其他服务商”，选择 IMAP。
> 2. 填写测试邮箱的地址和密码。IMAP 服务器 …，端口 993；SMTP 服务器 …，端口 465；加密方式均为 SSL/TLS。
> 3. 点按“连接账户”。
> 翻译功能需先在“设置 > 翻译”中选择服务，并填写用户自己的 API 密钥或服务器地址。
> 剪贴板权限只在用户主动粘贴时使用，例如写邮件时长按输入框并选择“粘贴”。
> Google 或 Microsoft 登录只用于访问用户自己的邮箱，不是本应用的账号登录方式。

**Icon:** `resources/app-icon/flectar-mail-nonmasked.png`, the one the app
installs. The store rounds it.

**Screenshots:** three to ten for each kind of device, 1080×1920 for phones,
1920×1280 for tablets and 1920×1080 for PCs, in Chinese and without another
system's status bar.

## How the AppGallery build differs

- **AI features and AI agents** are left out (`FLECTAR_AI=off`). AppGallery
  takes generative AI only with an algorithm filing and a security assessment
  [in China](https://developer.huawei.com/consumer/cn/doc/app/80301).
- **Google Translate** is left out (`FLECTAR_GOOGLE_TRANSLATE=off`). Google
  [wants its name in the description](https://docs.cloud.google.com/translate/attribution),
  and AppGallery wants
  [permission](https://developer.huawei.com/consumer/cn/doc/app/50106) before a
  description names another company's brand.
- **The version** has no suffix, so `0.1.0-beta.2` is `0.1.0` there. AppGallery
  [refuses versions named beta or test](https://developer.huawei.com/consumer/cn/doc/app/50170).
- **Gmail** is added with a Google app password, since the build has no Google
  client ID.
- **Updates** come from the store.
