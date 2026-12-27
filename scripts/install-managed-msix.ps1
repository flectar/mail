#Requires -Version 5.1
# Run as the signed-in user. See docs/windows-deployment.md.
param(
    [Parameter(Mandatory)] [string] $Bundle,
    [Parameter(Mandatory)] [string] $Publisher,
    [Parameter(Mandatory)] [version] $Version
)
$ErrorActionPreference = 'Stop'
$installed = Get-AppxPackage -Name Flectar.FlectarMail.Managed
if ($installed -and $installed.Publisher -ne $Publisher) {
    throw 'The installed package has a different publisher. Plan the data migration before switching.'
}
if ($installed -and [version] $installed.Version -ge $Version) { return }

# Never close the app under someone writing a draft. The update takes
# effect when they next open the app.
Add-AppxPackage -Path $Bundle -DeferRegistrationWhenPackagesAreInUse
