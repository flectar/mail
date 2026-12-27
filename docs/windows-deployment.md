# Deploy Flectar Mail on managed Windows PCs

Build one MSIX bundle from a published release and sign it with your
organization's certificate. Windows picks the right build for each PC,
x64 or Arm64. You control deployment and updates through Intune or a Group
Policy logon script. Users set up their own accounts and preferences.

## Prepare the PCs

The [package](../platform/windows/msix/AppxManifest.xml.in) requires
Windows 10 version 2004 (build 19041) or later. Test on a standard user
account with the same policies as the people receiving the app.

- Check [Allow all trusted apps to install](https://learn.microsoft.com/en-us/windows/application-management/sideload-apps-in-windows-10).
  [Sideloading is on by default](https://learn.microsoft.com/en-us/windows/msix/supported-platforms)
  on these versions of Windows. For the logon
  script, leave [BlockNonAdminUserInstall](https://learn.microsoft.com/en-us/windows/msix/group-policy-msix)
  disabled or unconfigured so a standard user can install the package.
- A certificate that chains to a trusted public authority normally needs
  no additional setup. For an internal authority, distribute its root to
  the PCs first. For a self-signed test certificate, install only its public
  certificate in **Local Computer → Trusted People**. Never put a signing
  certificate in **Trusted Root Certification Authorities**. See
  [Microsoft's certificate guidance](https://learn.microsoft.com/en-us/windows/msix/msix-troubleshooting-guide).

Choose a publisher subject you can keep. The package name and publisher
determine its [identity](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/package-identity-overview).
Changing either, including switching to a Store package or a package signed
by another publisher, normally installs a separate app with its own data.
[Back up local mail and drafts](#back-up-before-a-move) before removing the old package. For a change
of certificate subject on Windows 11, plan [persistent identity](https://learn.microsoft.com/en-us/windows/msix/package/persistent-identity)
before the old certificate expires. This build command doesn't create the
required migration files.

## Build the bundle

Use a trusted checkout of Flectar Mail on Windows with Python 3.11 or later,
a current Windows SDK with MakeAppx and MakePri, and a recent
[GitHub CLI](https://cli.github.com/) with `gh attestation verify`.
Sign in to github.com with `gh auth login`. Work in a private folder.
No Rust build or access to a private key is needed.

Choose a release from [GitHub](https://github.com/flectar/mail/releases)
starting with 0.1.0-beta.2. Supply the **exact subject** of your code signing
certificate, including spaces, quotes and the order of the fields. Windows
[requires this match](https://learn.microsoft.com/en-us/uwp/schemas/appxpackage/uapmanifestschema/element-f-identity).
The display name is the organization users will see.

For example, with PowerShell 7.3 or later and the certificate in your
personal certificate store, run this from the checkout. Replace the example
version and organization. For a service such as
[Azure Artifact Signing](https://learn.microsoft.com/en-us/windows/msix/package/sign-msix-package-guide),
use the publisher subject from the service in place of `$cert.Subject`
and its signing command in place of the local thumbprint example below.

```powershell
$ErrorActionPreference = 'Stop'
$thumbprint = Read-Host 'Code signing certificate thumbprint'
$cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$thumbprint"
$version = '0.1.0-beta.2'
$bundle = "flectar-mail-$version.msixbundle"
python -I scripts/build-msix.py managed --version $version `
    --publisher $cert.Subject --publisher-display-name 'Example & Co' $bundle
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed' }
```

The command downloads the two Windows ZIPs and `SHA256SUMS`. It
[verifies the GitHub attestation](https://cli.github.com/manual/gh_attestation_verify)
for the checksum file against Flectar's release workflow and the selected
tag, then checks both ZIPs by name and SHA-256 before unpacking either one.
It uses the same files, app extensions and version numbering as the
[Store package](microsoft-store.md), with a separate package name,
`Flectar.FlectarMail.Managed`.

## Sign and test

Have your signing service [sign the bundle](https://learn.microsoft.com/en-us/windows/msix/package/signing-package-overview)
and timestamp it. The signature covers both packages inside. Keep the private
key on the signing system.

For a certificate available to the Windows SDK's
[SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool),
use a shell with `signtool.exe` on the path and your provider's RFC 3161
timestamp URL. Here `/sha1` selects the certificate by thumbprint. Both
digests use SHA-256.

```powershell
$timestamp = Read-Host 'RFC 3161 timestamp URL'
signtool.exe sign /sha1 $cert.Thumbprint /fd SHA256 /tr $timestamp /td SHA256 $bundle
if ($LASTEXITCODE -ne 0) { throw 'Signing or timestamping failed' }
signtool.exe verify /pa /tw /v $bundle
if ($LASTEXITCODE -ne 0) { throw 'Signature or timestamp verification failed' }
```

On a test PC, install the signed bundle as a standard user with
[`Add-AppxPackage -Path .\flectar-mail-0.1.0-beta.2.msixbundle`](https://learn.microsoft.com/en-us/powershell/module/appx/add-appxpackage)
in Windows PowerShell. Start Flectar Mail from Start and check the publisher,
architecture and version with `Get-AppxPackage -Name Flectar.FlectarMail.Managed`.
Use one installation per user. The Store and managed packages register the
same notification handler.

## Back up before a move

Save exports outside the app's folders before moving or uninstalling it.

- In **Settings → Storage → Mail on this device**, choose **Export mail…**.
  For each POP3 account, choose **Export mail…** in the account removal
  dialog, then choose **Keep account**. Check for missing messages.
  You can import the resulting mbox files again.
- **Settings → Storage → Database snapshot → Export snapshot** keeps a
  copy of the database, including drafts. Flectar Mail can't load a
  snapshot. Send drafts or save them on the mail server and verify them
  there before removing the app.

## Move from the setup or ZIP build

Quit Flectar Mail, including the tray icon. Install the signed package,
uninstall the setup build or retire the ZIP copy, then start the package
from Start. Check that the user's accounts, local mail and drafts are there
before rolling this out. In the [migration test](../scripts/test-msix.ps1)
the package opened the original database in `%APPDATA%\flectar-mail` after
the setup build was uninstalled. Choose the default mail app and whether
to start Flectar Mail at sign-in again after the move.

On a fresh installation the package keeps its database under
`%LOCALAPPDATA%\Packages\<package family name>\LocalCache\Roaming\flectar-mail`.
Even after a move, [Windows can redirect newly created files](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes)
to the package's private folders. Uninstalling does not clear saved passwords from
Windows Credential Manager. Remove accounts in the app first when retiring
a PC and check Credential Manager for remaining entries.

## Deploy and update

- **Intune** — Add the signed bundle as a
  [Windows line-of-business app](https://learn.microsoft.com/en-us/intune/app-management/deployment/add-lob-windows).
  Check the publisher and version, then assign it to a pilot group before a
  wider rollout. To update, open the existing app's **Properties**, edit
  **App information**, replace the package file with the signed bundle for
  the higher version and verify **App version** before saving.
- **Group Policy** — [Software Installation cannot deploy MSIX directly](https://learn.microsoft.com/en-us/windows/msix/group-policy-msix).
  Assign a Windows PowerShell logon script in the user's context. Put the
  signed bundle on a share users can read and only administrators can change.
  Deploy [install-managed-msix.ps1](../scripts/install-managed-msix.ps1)
  with the following wrapper, saved as `update.ps1`. Only administrators
  should be able to change the folder or any of the three scripts.
  Start the wrapper in a separate Windows PowerShell process
  so that sign-in can finish while the app stays open.

```powershell
$ErrorActionPreference = 'Stop'
Start-Transcript -Path "$env:LOCALAPPDATA\flectar-mail-update.log"
try {
    $bundle = '\\files.example\software\flectar-mail-0.1.0-beta.2.msixbundle' # Signed file on your share
    $publisher = 'CN=Example' # Exact subject on the signing certificate
    $version = '1.100.1002.0' # Package version printed by the build command
    & "$PSScriptRoot\install-managed-msix.ps1" -Bundle $bundle -Publisher $publisher -Version $version | Out-Host
} catch {
    Write-Host "Update failed: $_"
    throw
} finally {
    Stop-Transcript
}
```

Save the logon script alongside both files.

```powershell
$wrapper = Join-Path $PSScriptRoot 'update.ps1'
Start-Process powershell.exe -WindowStyle Hidden -ArgumentList "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$wrapper`""
```

The [execution policy](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_execution_policies?view=powershell-5.1)
option applies to the new process. Group Policy takes precedence. With
`AllSigned`, sign all three scripts with a trusted publisher.

The script uses [deferred registration](https://learn.microsoft.com/en-us/uwp/api/windows.management.deployment.addpackageoptions.deferregistrationwhenpackagesareinuse)
on Windows 10 version 2004 (build 19041) and later. Check that
`(Get-Command Add-AppxPackage).Parameters.ContainsKey('DeferRegistrationWhenPackagesAreInUse')`
returns `True` in Windows PowerShell. When the app is running,
[`Add-AppxPackage`](https://learn.microsoft.com/en-us/powershell/module/appx/add-appxpackage)
can stage an update without closing a draft. The script checks the registered
version. If the old version is still active, it waits for the user to quit
the app, including the tray icon, and retries the update. Leave the share
available until the new version is registered.

Signing out or restarting doesn't count as quitting if the app starts
at sign-in. Ask people to quit it from the tray after an update, and
check the installed versions afterwards.

For a failed update, check `%LOCALAPPDATA%\flectar-mail-update.log` in
the user's session and run [`Get-AppxLog`](https://learn.microsoft.com/en-us/powershell/module/appx/get-appxlog?view=windowsserver2022-ps)
in Windows PowerShell for the latest deployment. If the wrapper couldn't
start, check the script policy and access to the share.

For each update, sign a higher version with the same publisher subject and
deploy it over the existing package. The build command prints the version
for the logon script. For example, 0.1.0-beta.2 is `1.100.1002.0`.
The app skips GitHub update checks when running as a package. Keep the
package installed between versions. Uninstalling removes its private data,
including any local mail and drafts there.
