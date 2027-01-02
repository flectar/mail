using namespace System.IO
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

function Get-PersonalInventory {
    $reader = [X509Store]::new([StoreName]::My, [StoreLocation]::CurrentUser)
    try {
        $reader.Open([OpenFlags]::ReadOnly -bor [OpenFlags]::IncludeArchived)
        foreach ($cert in $reader.Certificates) {
            "$($cert.GetCertHashString([HashAlgorithmName]::SHA256)) $($cert.Archived)"
            $cert.Dispose()
        }
    } finally { $reader.Dispose() }
    # Compare metadata only. Never read a key file.
    $path = Join-Path $env:APPDATA 'Microsoft/Crypto/Keys'
    if (Test-Path -LiteralPath $path) {
        foreach ($file in Get-ChildItem -LiteralPath $path -File -Force) {
            "$($file.Name) $($file.Length) $($file.LastWriteTimeUtc.Ticks)"
        }
    }
}

function Get-InventorySnapshot {
    (Get-PersonalInventory | Sort-Object) -join "`n"
}
