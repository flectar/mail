# Deploy Flectar Mail on managed Windows PCs

Build one MSIX bundle from a published release and sign it with your
organization's certificate. Windows picks the right build for each PC,
x64 or Arm64. You control deployment and updates through Intune or a Group
Policy logon script. Users set up their own accounts and preferences.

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
version and organization.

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
and timestamp it. The signature covers both packages inside. Each target PC
must trust your code signing certificate and allow trusted apps from outside
the Store. Keep the private key on the signing system.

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
same notification handler, and an existing ZIP or setup installation can
share its data with a packaged app.

## Deploy and update

- **Intune** — Add the signed bundle as a
  [Windows line-of-business app](https://learn.microsoft.com/en-us/intune/app-management/deployment/add-lob-windows).
  Check the publisher and version, then assign it to a pilot group before a
  wider rollout.
- **Group Policy** — [Software Installation cannot deploy MSIX directly](https://learn.microsoft.com/en-us/windows/msix/group-policy-msix).
  Assign a Windows PowerShell logon script in the user's context. Put the
  signed bundle on a share users can read and only administrators can change.
  Set the share path, certificate subject and target package version in the
  example below.

```powershell
$ErrorActionPreference = 'Stop'
$bundle = '\\files.example\software\flectar-mail-0.1.0-beta.2.msixbundle'
$installed = Get-AppxPackage -Name Flectar.FlectarMail.Managed -Publisher 'CN=Example'
if (-not $installed -or [version]$installed.Version -lt [version]'1.100.1002.0') {
    Add-AppxPackage -Path $bundle
}
```

For each update, sign a higher version with the same publisher subject and
deploy it over the existing package. The build command prints the version
for the logon script. For example, 0.1.0-beta.2 is `1.100.1002.0`.
The app skips GitHub update checks when running as a package.
Avoid uninstalling between versions. Windows removes the package's private
data on uninstall, which can include local mail and drafts.
