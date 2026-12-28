#Requires -Version 5.1
<#
.SYNOPSIS
Installs an MSIX package with a throwaway signature, starts the app
with its package identity, and removes it again.

.DESCRIPTION
Run this only on a disposable machine such as a CI runner: it trusts a new
self-signed certificate for package installs while it runs. Only the tested
copy carries this signature. The Store or the organization signs the original.

The checks cover what packaging changes for the app: the package installs
and starts, the app's AppData writes land in the package's private folder,
and removing the package removes that data too.

Windows PowerShell 5.1 runs it, because PowerShell 7 cannot load the Appx
module natively everywhere.

.PARAMETER Package
The unsigned .msix or .msixbundle to test.

.PARAMETER Earlier
A lower version of the managed package for testing updates during use.

.PARAMETER Setup
The verified setup installer for testing a move to the managed package.
#>
param(
    [Parameter(Mandatory)] [string] $Package,
    [string] $Earlier,
    [string] $Setup
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Find-SdkTool([string] $Name) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $architectures = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64', 'x64', 'x86' } else { 'x64', 'x86' }
    $versions = Get-ChildItem $kits -Directory | Where-Object Name -Match '^10\.[0-9.]+$' |
        Sort-Object { [version] $_.Name } -Descending
    foreach ($version in $versions) {
        foreach ($architecture in $architectures) {
            $tool = Join-Path $version.FullName "$architecture\$Name"
            if (Test-Path $tool) { return $tool }
        }
    }
    throw "$Name was not found in a Windows SDK under $kits"
}

function Get-PackageIdentity([string] $Path) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($Path)
    try {
        $entry = $archive.GetEntry('AppxManifest.xml')
        if (-not $entry) { $entry = $archive.GetEntry('AppxMetadata/AppxBundleManifest.xml') }
        if (-not $entry) { throw "$Path has no package manifest" }
        $reader = [IO.StreamReader]::new($entry.Open())
        try { [xml] $manifest = $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally {
        $archive.Dispose()
    }
    return $manifest.DocumentElement.Identity
}

# Start a packaged app by its application user model ID, as Start does. This
# gives the process its package identity, which running the executable from
# the install folder would not.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class PackagedApp
{
    [ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IApplicationActivationManager
    {
        [PreserveSig]
        int ActivateApplication([MarshalAs(UnmanagedType.LPWStr)] string appUserModelId,
            [MarshalAs(UnmanagedType.LPWStr)] string arguments, int options, out uint processId);
    }

    [ComImport, Guid("45BA127D-10A8-46EA-8AB7-56EA9078943C")]
    private class ApplicationActivationManager { }

    public static uint Start(string appUserModelId)
    {
        var manager = (IApplicationActivationManager)new ApplicationActivationManager();
        uint processId;
        Marshal.ThrowExceptionForHR(manager.ActivateApplication(appUserModelId, null, 0, out processId));
        return processId;
    }
}
'@

function Stop-TestApp([int] $ProcessId) {
    $app = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if (-not $app) { return }
    # The disposable app has no accounts. Closing its window can leave it in the tray.
    if ($app.CloseMainWindow() -and $app.WaitForExit(10000)) { return }
    if (-not $app.HasExited) { $app.Kill() }
    if (-not $app.WaitForExit(30000)) { throw "Process $ProcessId did not stop" }
}

function Assert-AppVersion($Installed, [int] $ProcessId, [version] $Expected) {
    $app = Get-Process -Id $ProcessId
    $exe = Join-Path $Installed.InstallLocation 'flectar-mail.exe'
    if ([version] $Installed.Version -ne $Expected -or $app.Path -ne $exe) {
        throw "Expected $Expected from $exe, got $($Installed.Version) from $($app.Path)"
    }
    Write-Host "Running $Expected from $exe"
}

# This is also the command deployed by the logon script in the guide.
function Install-ManagedPackage([string] $Path) {
    $info = Get-PackageIdentity $Path
    & "$PSScriptRoot\install-managed-msix.ps1" -Bundle $Path -Publisher $info.Publisher -Version $info.Version
}

function Test-Marker {
    # cmdkey also echoes the query on a miss. Match an actual target row.
    $target = '^\s*Target:\s+.*' + [regex]::Escape($marker) + '\s*$'
    return [bool] (cmdkey.exe "/list:$marker" | Select-String -Pattern $target)
}

function Invoke-Setup([string] $Path) {
    $result = Start-Process -FilePath $Path -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -PassThru -Wait
    if ($result.ExitCode -ne 0) { throw "$Path exited with $($result.ExitCode)" }
}

function Test-DatabaseOpen([string] $Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    try {
        [IO.File]::Open($Path, 'Open', 'Read', 'None').Dispose()
        return $false
    } catch [IO.IOException] {
        # ERROR_SHARING_VIOLATION: the app has an open handle to this database.
        if (($_.Exception.GetBaseException().HResult -band 0xffff) -ne 32) { throw }
        return $true
    }
}

function Wait-DatabaseOpen([string] $Path, [int] $ProcessId) {
    $deadline = (Get-Date).AddSeconds(90)
    while (-not (Test-DatabaseOpen $Path)) {
        if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
            throw "Process $ProcessId exited before opening $Path"
        }
        if ((Get-Date) -gt $deadline) { throw "The app did not open $Path" }
        Start-Sleep -Milliseconds 500
    }
}

function Test-SetupMigration([string] $Installer, [string] $Bundle) {
    $directory = Join-Path $env:LOCALAPPDATA 'Programs\Flectar Mail'
    $original = Join-Path $env:APPDATA 'flectar-mail\flectar-mail.db'
    if ((Test-Path $directory) -or (Test-Path $original)) { throw 'Expected a clean test PC' }
    Invoke-Setup $Installer
    $app = Start-Process -FilePath (Join-Path $directory 'flectar-mail.exe') -PassThru
    try {
        Wait-DatabaseOpen $original $app.Id
        Start-Sleep -Seconds 5
    } finally {
        Stop-TestApp $app.Id
    }
    $before = (Get-FileHash $original).Hash
    Install-ManagedPackage $Bundle
    Invoke-Setup (Join-Path $directory 'unins000.exe')
    if ((Test-Path (Join-Path $directory 'flectar-mail.exe')) -or (Get-FileHash $original).Hash -ne $before) {
        throw 'Removing the setup installation failed or changed the original database'
    }
    $package = Get-AppxPackage -Name $identity.Name
    $started = [PackagedApp]::Start("$($package.PackageFamilyName)!FlectarMail")
    try {
        Wait-DatabaseOpen $original $started
        Assert-AppVersion $package $started $identity.Version
        if (Test-Path $database) { throw "The package created another database at $database" }
        Write-Host "After setup removal the package opened the original database at $original"
    } finally {
        Stop-TestApp $started
    }
}

$Package = (Resolve-Path $Package).Path
$identity = Get-PackageIdentity $Package
$work = Join-Path ([IO.Path]::GetTempPath()) "flectar-msix-test-$([guid]::NewGuid())"
New-Item -ItemType Directory $work | Out-Null
$signed = Join-Path $work (Split-Path $Package -Leaf)
Copy-Item $Package $signed

# The signing certificate's subject must equal the manifest's publisher.
$certificate = New-SelfSignedCertificate -Type Custom -Subject $identity.Publisher `
    -KeyUsage DigitalSignature -FriendlyName 'Flectar Mail package test' `
    -CertStoreLocation 'Cert:\CurrentUser\My' `
    -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
$trustedCertificate = "Cert:\LocalMachine\TrustedPeople\$($certificate.Thumbprint)"
$installed = $null
$processId = $null
$marker = "FlectarTest-$([guid]::NewGuid())"
$written = $false
try {
    $certificateFile = Join-Path $work 'package-test.cer'
    Export-Certificate -Cert $certificate -FilePath $certificateFile | Out-Null
    Import-Certificate -FilePath $certificateFile -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople' | Out-Null
    $initial = $signed
    if ($Earlier) {
        $initial = Join-Path $work 'previous.msixbundle'
        Copy-Item $Earlier $initial
    }
    foreach ($path in @($initial, $signed) | Select-Object -Unique) {
        & (Find-SdkTool 'signtool.exe') sign /fd SHA256 /sha1 $certificate.Thumbprint $path
        if ($LASTEXITCODE -ne 0) { throw "signtool failed with exit code $LASTEXITCODE" }
    }
    if ($Earlier) { Install-ManagedPackage $initial } else { Add-AppxPackage -Path $signed }
    $installed = Get-AppxPackage -Name $identity.Name
    if (-not $installed) { throw "$($identity.Name) is not installed after Add-AppxPackage" }
    $installed | Format-List Name, PackageFullName, Architecture, Version, InstallLocation

    $packageData = Join-Path $env:LOCALAPPDATA "Packages\$($installed.PackageFamilyName)"
    $database = Join-Path $packageData 'LocalCache\Roaming\flectar-mail\flectar-mail.db'
    $unpackagedData = Join-Path $env:APPDATA 'flectar-mail'
    $hadUnpackagedData = Test-Path $unpackagedData

    $processId = [PackagedApp]::Start("$($installed.PackageFamilyName)!FlectarMail")
    $deadline = (Get-Date).AddSeconds(90)
    while (-not (Test-Path $database)) {
        if (-not (Get-Process -Id $processId -ErrorAction SilentlyContinue)) {
            throw 'The packaged app exited during startup'
        }
        if ((Get-Date) -gt $deadline) { throw "The packaged app did not create $database" }
        Start-Sleep -Milliseconds 500
    }
    $process = Get-Process -Id $processId
    Assert-AppVersion $installed $processId (Get-PackageIdentity $initial).Version
    if (-not $hadUnpackagedData -and (Test-Path $unpackagedData)) {
        throw "The packaged app wrote $unpackagedData instead of its package folder"
    }
    Start-Sleep -Seconds 5
    if ($process.HasExited) { throw "The packaged app exited with code $($process.ExitCode) after startup" }
    Write-Host "The packaged app is running and keeps its data in $packageData"
    if ($Earlier) {
        if ([version] $identity.Version -le [version] $installed.Version) { throw 'Expected an upgrade' }
        $appId = "$($installed.PackageFamilyName)!FlectarMail"
        if ($PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -ne 1) {
            throw 'Test the logon policy with Windows PowerShell 5.1'
        }
        # Use the same wrapper and launch command as the deployment guide,
        # with the trial's signed bundle and a path containing a space.
        $folder = New-Item -ItemType Directory -Path (Join-Path $work 'logon scripts')
        Copy-Item "$PSScriptRoot\install-managed-msix.ps1" $folder.FullName
        $wrapper = Join-Path $folder.FullName 'update.ps1'
        $log = Join-Path $env:LOCALAPPDATA 'flectar-mail-update.log'
        $refusal = Join-Path $work 'restricted.txt'
        if (Test-Path $log) { throw "Expected a clean test machine without $log" }
        $env:FLECTAR_TEST_BUNDLE = $signed
        $env:FLECTAR_TEST_PUBLISHER = $identity.Publisher
        $env:FLECTAR_TEST_VERSION = $identity.Version
        @'
$ErrorActionPreference = 'Stop'
Start-Transcript -Path "$env:LOCALAPPDATA\flectar-mail-update.log"
try {
    $bundle = $env:FLECTAR_TEST_BUNDLE
    $publisher = $env:FLECTAR_TEST_PUBLISHER
    $version = $env:FLECTAR_TEST_VERSION
    & "$PSScriptRoot\install-managed-msix.ps1" -Bundle $bundle -Publisher $publisher -Version $version | Out-Host
} catch {
    Write-Host "Update failed: $_"
    throw
} finally {
    Stop-Transcript
}
'@ | Set-Content -Encoding UTF8 -LiteralPath $wrapper
        $policy = Get-ExecutionPolicy -Scope CurrentUser
        $inherited = $env:PSExecutionPolicyPreference
        $update = $null
        try {
            # GitHub's shell can pass its own process policy down to children.
            Remove-Item Env:PSExecutionPolicyPreference -ErrorAction SilentlyContinue
            Set-ExecutionPolicy Restricted -Scope CurrentUser -Force
            if ((Get-ExecutionPolicy) -ne 'Restricted' -or $env:PSExecutionPolicyPreference) {
                throw 'Expected the default Windows client policy with no inherited override'
            }
            $control = Start-Process powershell.exe -WindowStyle Hidden -ArgumentList "-NoProfile -NonInteractive -File `"$wrapper`"" -PassThru -RedirectStandardError $refusal
            if (-not $control.WaitForExit(30000)) {
                $control.Kill()
                throw 'The control did not stop under Restricted'
            }
            $control.WaitForExit()
            if ($control.ExitCode -eq 0 -or (Get-Content -Raw $refusal) -notmatch 'PSSecurityException|running scripts is disabled') {
                throw "The control did not report a policy refusal: $(Get-Content -Raw $refusal)"
            }
            Write-Host 'Restricted refused the same command without the process option'
            $update = Start-Process powershell.exe -WindowStyle Hidden -ArgumentList "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$wrapper`"" -PassThru
            $deadline = (Get-Date).AddSeconds(90)
            while (-not ((Test-Path $log) -and (Select-String -Path $log -SimpleMatch 'Waiting for Flectar Mail' -Quiet))) {
                if ($update.HasExited -or (Get-Date) -gt $deadline) {
                    if (Test-Path $log) { Get-Content $log }
                    throw 'The logon script did not defer the update'
                }
                Start-Sleep -Milliseconds 500
            }
            if ($process.HasExited) { throw 'The update closed a running application' }
            Write-Host "The app stayed open during the update to $($identity.Version)"
            Stop-TestApp $processId
            $processId = $null
            if (-not $update.WaitForExit(90000)) { throw 'The update timed out after app exit' }
            Get-Content $log
            if ($update.ExitCode -ne 0) { throw 'The logon update failed' }
        } finally {
            if ($update -and -not $update.HasExited) { $update.Kill() }
            Set-ExecutionPolicy $policy -Scope CurrentUser -Force
            $env:PSExecutionPolicyPreference = $inherited
            Remove-Item Env:FLECTAR_TEST_BUNDLE, Env:FLECTAR_TEST_PUBLISHER, Env:FLECTAR_TEST_VERSION
            Remove-Item -LiteralPath $log -ErrorAction SilentlyContinue
        }
        $processId = [PackagedApp]::Start($appId)
        Start-Sleep -Seconds 5
        $installed = Get-AppxPackage -Name $identity.Name
        Assert-AppVersion $installed $processId $identity.Version
        if (-not (Test-Path $database)) { throw 'The update lost the private database' }
        Stop-TestApp $processId
        $processId = $null
        Remove-AppxPackage -Package $installed.PackageFullName
        if (Test-Path $packageData) { throw "Removing the package left $packageData behind" }
    }
    if ($Setup) {
        Test-SetupMigration (Resolve-Path $Setup).Path $signed

        # Use a unique dummy entry under the package identity. No mail account is needed.
        if (Test-Marker) { throw 'Unexpected pre-existing test entry' }
        Invoke-CommandInDesktopPackage -PackageFamilyName $installed.PackageFamilyName -AppId FlectarMail `
            -Command "$env:SystemRoot\System32\cmdkey.exe" -Args "/generic:$marker /user:test /pass:placeholder"
        $deadline = (Get-Date).AddSeconds(30)
        while (-not (Test-Marker)) {
            if ((Get-Date) -gt $deadline) { throw 'The test entry was not written to Credential Manager' }
            Start-Sleep -Milliseconds 500
        }
        $written = $true
        Write-Host 'The package created the Credential Manager test entry'
    }
} finally {
    try {
        if ($processId) { Stop-TestApp $processId }
        if ($installed) { Get-AppxPackage -Name $identity.Name | Remove-AppxPackage }
        if ($written) {
            if (-not (Test-Marker)) { throw 'Uninstall removed the Credential Manager test entry' }
            Write-Host 'The Credential Manager test entry survived package removal'
        }
    } finally {
        if ($written) { cmdkey.exe "/delete:$marker" | Out-Null }
        Remove-Item $trustedCertificate -ErrorAction SilentlyContinue
        Remove-Item "Cert:\CurrentUser\My\$($certificate.Thumbprint)" -ErrorAction SilentlyContinue
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if (Get-AppxPackage -Name $identity.Name) { throw "$($identity.Name) is still installed" }
if (Test-Path $packageData) { throw "Removing the package left $packageData behind" }
Write-Host "Installed, started and removed $(Split-Path $Package -Leaf)"
