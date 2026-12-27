#Requires -Version 5.1
# Run as the signed-in user. See docs/windows-deployment.md.
param(
    [Parameter(Mandatory)] [string] $Bundle,
    [Parameter(Mandatory)] [string] $Publisher,
    [Parameter(Mandatory)] [version] $Version
)
$ErrorActionPreference = 'Stop'
$name = 'Flectar.FlectarMail.Managed'
$session = (Get-Process -Id $PID).SessionId
$retried = $false
while ($true) {
    $installed = Get-AppxPackage -Name $name
    if ($installed -and $installed.Publisher -ne $Publisher) {
        throw 'The installed package has a different publisher. Plan the data migration before switching.'
    }
    if ($installed -and [version] $installed.Version -ge $Version) { return }

    # Windows can leave the old version registered even on the next launch.
    # Stage first. If necessary, retry once the user quits the app, without
    # ever forcing a shutdown or installing an older version.
    Add-AppxPackage -Path $Bundle -DeferRegistrationWhenPackagesAreInUse
    $registered = Get-AppxPackage -Name $name
    if ($registered -and $registered.Publisher -eq $Publisher -and [version] $registered.Version -ge $Version) {
        return
    }
    if (-not $installed) { throw "Check the publisher and version of $Bundle" }
    $exe = Join-Path $installed.InstallLocation 'flectar-mail.exe'
    $running = Get-Process -Name flectar-mail -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session -and $_.Path -eq $exe }
    if (-not $running) {
        if (-not $retried) {
            # The user can quit while Windows is staging the update.
            $retried = $true
            Start-Sleep -Seconds 2
            continue
        }
        throw "The requested version $Version was not registered. Check $Bundle and the deployment log."
    }
    Write-Output "Waiting for Flectar Mail to exit before registering $Version"
    foreach ($app in $running) { $app.WaitForExit() }
    Start-Sleep -Seconds 2
}
