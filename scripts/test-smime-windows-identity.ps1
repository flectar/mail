using namespace System.IO
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

# The only writable store in this test is the disposable runner's personal
# store. Never install a root or export a private key.
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
    $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') {
    throw 'Only run this test on a GitHub-hosted Windows machine.'
}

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

function Remove-TrialIdentity {
    try {
        if ($old) { $store.Remove($old) }
        if ($renewal) { $store.Remove($renewal) }
    } finally {
        $store.Dispose()
        if ($old) { $old.Dispose() }
        if ($renewal) { $renewal.Dispose() }
        if ($rsa) { $rsa.Dispose() }
        if ($key) { $key.Delete() }
        Remove-Item -LiteralPath $dir -Recurse -Force
        Remove-Item Env:MAIL_IDENTITY_DIR
    }
    if ([CngKey]::Exists($label) -or $initial -cne (Get-InventorySnapshot)) {
        throw 'The initial inventory was not restored'
    }
    Write-Output 'Personal certificate and user key inventories restored.'
}

$label = 'MailTrial-' + [Guid]::NewGuid().ToString('N')
$dir = Join-Path $env:RUNNER_TEMP $label
$initial = Get-InventorySnapshot
if ([CngKey]::Exists($label)) { throw 'Expected an unused key name' }
$null = New-Item -ItemType Directory -Path $dir
$env:MAIL_IDENTITY_DIR = $dir
$store = [X509Store]::new([StoreName]::My, [StoreLocation]::CurrentUser)
$key = $rsa = $old = $renewal = $trial = $failure = $null
try {
    $options = [CngKeyCreationParameters]::new()
    $options.Provider = [CngProvider]::MicrosoftSoftwareKeyStorageProvider
    $options.ExportPolicy = [CngExportPolicies]::None
    $options.Parameters.Add([CngProperty]::new('Length', [BitConverter]::GetBytes([int]2048), [CngPropertyOptions]::None))
    $key = [CngKey]::Create([CngAlgorithm]::Rsa, $label, $options)
    if ($key.ExportPolicy -ne [CngExportPolicies]::None -or $key.IsEphemeral) { throw 'Unexpected key options' }
    $rsa = [RSACng]::new($key)
    $name = [X500DistinguishedName]::new("CN=$label")
    $req = [CertificateRequest]::new($name, $rsa, [HashAlgorithmName]::SHA256, [RSASignaturePadding]::Pkcs1)
    $req.CertificateExtensions.Add([X509KeyUsageExtension]::new([X509KeyUsageFlags]::KeyEncipherment, $true))
    $req.CertificateExtensions.Add([X509SubjectKeyIdentifierExtension]::new($req.PublicKey, $false))
    $usage = [OidCollection]::new()
    $null = $usage.Add([Oid]::new('1.3.6.1.5.5.7.3.4'))
    $req.CertificateExtensions.Add([X509EnhancedKeyUsageExtension]::new($usage, $false))
    $san = [SubjectAlternativeNameBuilder]::new()
    $san.AddEmailAddress('inbox@example.test')
    $req.CertificateExtensions.Add($san.Build())
    $now = [DateTimeOffset]::UtcNow
    $old = $req.CreateSelfSigned($now.AddDays(-2), $now.AddDays(-1))
    $renewal = $req.CreateSelfSigned($now.AddMinutes(-5), $now.AddDays(1))
    $store.Open([OpenFlags]::ReadWrite -bor [OpenFlags]::IncludeArchived)
    $store.Add($old)
    $store.Add($renewal)
    # Change the copy in the store, not the detached certificate.
    $fingerprint = $old.GetCertHashString([HashAlgorithmName]::SHA256)
    foreach ($cert in $store.Certificates) {
        try {
            if ($cert.GetCertHashString([HashAlgorithmName]::SHA256) -ceq $fingerprint) {
                $cert.Archived = $true
            }
        } finally { $cert.Dispose() }
    }
    if ("$fingerprint True" -cnotin (Get-PersonalInventory)) { throw 'The old certificate was not archived' }
    [File]::WriteAllBytes("$dir/old.der", $old.RawData)
    [File]::WriteAllBytes("$dir/renewal.der", $renewal.RawData)
    [File]::WriteAllText("$dir/content.eml", "Content-Type: text/plain`r`n`r`nOnly a test.`r`n")
    openssl x509 -in "$dir/old.der" -inform DER -out "$dir/old.pem"
    if ($LASTEXITCODE) { throw 'Could not convert the public certificate' }
    $opts = @('-recip', "$dir/old.pem", '-keyopt', 'rsa_padding_mode:oaep',
              '-keyopt', 'rsa_oaep_md:sha256', '-keyopt', 'rsa_mgf1_md:sha256')
    openssl cms -encrypt -binary -outform SMIME -in "$dir/content.eml" -out "$dir/serial.eml" -aes-128-gcm @opts
    if ($LASTEXITCODE) { throw 'Could not make the message addressed by serial number' }
    openssl cms -encrypt -binary -outform SMIME -in "$dir/content.eml" -out "$dir/stream.eml" -aes-256-gcm -stream -keyid @opts
    if ($LASTEXITCODE) { throw 'Could not make the message addressed by key identifier' }
    $signed = Join-Path $PSScriptRoot '../crates/flectar-mail-core/src/smime/examples/cades.eml'
    openssl cms -encrypt -binary -outform SMIME -in $signed -out "$dir/signed.eml" -aes-256-gcm @opts
    if ($LASTEXITCODE) { throw 'Could not encrypt the signed example' }

    $before = Get-InventorySnapshot
    $readerCase = 'reader_window_tests::smime_opens_one_message_in_the_requesting_window'
    $result = cargo test --locked -p flectar-mail --lib --no-default-features --features remote-content $readerCase -- --exact --ignored
    $result | Write-Output
    if ($LASTEXITCODE -or -not ($result -match 'test result: ok. 1 passed')) {
        throw 'The reader did not open the selected message'
    }
    $case = 'smime::decrypt::personal::hosted::installed_certificates'
    $arguments = @('test', '--locked', '-p', 'flectar-mail-core', '--lib', $case, '--', '--ignored', '--exact', '--nocapture')
    $trial = Start-Process cargo -ArgumentList $arguments -NoNewWindow -PassThru
    while (-not (Test-Path -LiteralPath "$dir/selected")) {
        if ($trial.WaitForExit(100)) { throw 'The test ended before the removal check' }
    }
    if ($before -cne (Get-InventorySnapshot)) { throw 'The application changed the personal store or user key files' }
    $store.Remove($old)
    $before = Get-InventorySnapshot
    [File]::WriteAllText("$dir/removed", '')
    if (-not $trial.WaitForExit(90000) -or $trial.ExitCode -ne 0) { throw 'The personal certificate test failed' }
    if ($before -cne (Get-InventorySnapshot)) { throw 'The application changed the remaining identity' }
} catch {
    $failure = $_
    throw
} finally {
    try {
        try {
            if ($trial -and -not $trial.HasExited) {
                $trial.Kill($true)
                $trial.WaitForExit()
            }
        } finally {
            if ($trial) { $trial.Dispose() }
            Remove-TrialIdentity
        }
    } catch {
        if (-not $failure) { throw }
        Write-Warning "Cleanup also failed: $($_.Exception.Message)"
    }
}
