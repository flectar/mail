# Takes away all that Flectar Mail test keeps on this computer: its mail, its settings and the stored sign-in.
# An installed Flectar Mail has other names for all of these and stays as it is. The report on the desktop stays too.
$left = @()
Get-Process flectar-mail-test -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
foreach ($line in cmdkey /list) {
    if ($line -match '(\d+:\S*\.flectar-mail-test-\S+)') {
        $name = $Matches[1]
        cmdkey "/delete:$name" | Out-Null
        if ($LASTEXITCODE -ne 0) { $left += "the stored sign-in $name" }
    }
}
$places = @(
    (Join-Path $env:APPDATA 'flectar-mail-test'),
    (Join-Path $env:LOCALAPPDATA 'flectar-mail-test'),
    'HKCU:\Software\Classes\AppUserModelId\Flectar.FlectarMail.Test',
    'HKCU:\Software\Classes\CLSID\{9C3D5A17-6E42-4B8F-A1D6-52E07B94C3F1}'
)
foreach ($place in $places) {
    if (Test-Path -LiteralPath $place) {
        Remove-Item -LiteralPath $place -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $place) { $left += $place }
    }
}
foreach ($key in 'Run', 'Explorer\StartupApproved\Run') {
    Remove-ItemProperty -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\$key" -Name 'Flectar Mail test' -ErrorAction SilentlyContinue
}
if ($left) {
    Write-Host 'These are still there. Please restart the computer and start this file again.'
    $left | ForEach-Object { Write-Host "  $_" }
    exit 1
}
Write-Host 'Flectar Mail test is gone from this computer, its stored sign-in too.'
Write-Host 'You can delete its folder and the report on your desktop now.'
