using namespace System.IO
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

# Called by test-smime-certificates.py only inside its temporary directory.
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
    $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:MAIL_TEST_PERSONAL -ne 'true' -or -not $env:MAIL_TEST_DIR) {
    throw 'Only run the personal signing trial on a GitHub-hosted Windows machine.'
}
. "$PSScriptRoot/smime-windows-inventory.ps1"

# Change only the test certificate's local policy, leaving its DER and key
# alone. The process under test opens the store read-only throughout.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Security.Cryptography.X509Certificates;
public static class TrialUsage {
    [StructLayout(LayoutKind.Sequential)]
    private struct Usage { public uint Count; public IntPtr Ids; }
    [DllImport("crypt32.dll", SetLastError = true)]
    private static extern bool CertSetEnhancedKeyUsage(IntPtr cert, ref Usage usage);
    public static void Set(X509Certificate2 cert, string oid) {
        IntPtr value = Marshal.StringToCoTaskMemAnsi(oid);
        var usage = new Usage { Count = 1, Ids = Marshal.AllocCoTaskMem(IntPtr.Size) };
        try {
            Marshal.WriteIntPtr(usage.Ids, value);
            if (!CertSetEnhancedKeyUsage(cert.Handle, ref usage))
                throw new System.ComponentModel.Win32Exception();
            GC.KeepAlive(cert);
        } finally {
            Marshal.FreeCoTaskMem(usage.Ids);
            Marshal.FreeCoTaskMem(value);
        }
    }
}
'@

$dir = $env:MAIL_TEST_DIR
$initial = Get-InventorySnapshot
$store = [X509Store]::new([StoreName]::My, [StoreLocation]::CurrentUser)
$keys = @{}
$certs = @{}
$trial = $null
try {
    $store.Open([OpenFlags]::ReadWrite -bor [OpenFlags]::IncludeArchived)
    Push-Location -LiteralPath $dir
    try {
        foreach ($kind in 'rsa', 'ec') {
            $name = 'MailSign-' + [Guid]::NewGuid().ToString('N')
            if ([CngKey]::Exists($name)) { throw 'Expected an unused key name' }
            $options = [CngKeyCreationParameters]::new()
            $options.Provider = [CngProvider]::MicrosoftSoftwareKeyStorageProvider
            $options.ExportPolicy = [CngExportPolicies]::None
            $options.KeyUsage = [CngKeyUsages]::Signing
            $algorithm = [CngAlgorithm]::ECDsaP256
            if ($kind -eq 'rsa') {
                $algorithm = [CngAlgorithm]::Rsa
                $options.Parameters.Add([CngProperty]::new('Length', [BitConverter]::GetBytes([int]2048), [CngPropertyOptions]::None))
            }
            $key = [CngKey]::Create($algorithm, $name, $options)
            $keys[$kind] = $key
            if ($key.ExportPolicy -ne [CngExportPolicies]::None -or $key.IsEphemeral) { throw 'Unexpected key options' }
            $subject = [X500DistinguishedName]::new("CN=$name")
            $signer = $public = $null
            try {
                if ($kind -eq 'rsa') {
                    $signer = [RSACng]::new($key)
                    $request = [CertificateRequest]::new($subject, $signer, [HashAlgorithmName]::SHA256, [RSASignaturePadding]::Pkcs1)
                } else {
                    $signer = [ECDsaCng]::new($key)
                    $request = [CertificateRequest]::new($subject, $signer, [HashAlgorithmName]::SHA256)
                }
                [File]::WriteAllText("$dir/request.pem", $request.CreateSigningRequestPem())
                openssl ca -batch -notext -config issuer.cnf -in request.pem -out personal.pem -extfile cng.cnf -extensions cert
                if ($LASTEXITCODE) { throw 'Could not issue the temporary signing certificate' }
                $public = [X509CertificateLoader]::LoadCertificateFromFile("$dir/personal.pem")
                if ($kind -eq 'rsa') {
                    $certs[$kind] = [RSACertificateExtensions]::CopyWithPrivateKey($public, $signer)
                } else {
                    $certs[$kind] = [ECDsaCertificateExtensions]::CopyWithPrivateKey($public, $signer)
                }
                $store.Add($certs[$kind])
                [File]::WriteAllBytes("$dir/cng-$kind.der", $certs[$kind].RawData)
            } finally {
                if ($public) { $public.Dispose() }
                if ($signer) { $signer.Dispose() }
            }
        }
        openssl ca -batch -config issuer.cnf -gencrl -out list.pem
        if ($LASTEXITCODE) { throw 'Could not refresh the test revocation list' }
        openssl crl -in list.pem -outform DER -out issuer.crl
        if ($LASTEXITCODE) { throw 'Could not encode the test revocation list' }
    } finally { Pop-Location }

    $before = Get-InventorySnapshot
    $case = 'smime::signing::windows::hosted::sign_with_installed_keys'
    $arguments = @('test', '--locked', '-p', 'flectar-mail-core', '--lib', $case, '--', '--ignored', '--exact', '--nocapture')
    $trial = Start-Process cargo -ArgumentList $arguments -NoNewWindow -PassThru
    while (-not (Test-Path -LiteralPath "$dir/cng-selected")) {
        if ($trial.WaitForExit(100)) { throw 'The signing test ended before the usage check' }
    }
    if ($before -cne (Get-InventorySnapshot)) { throw 'Signing changed the personal store or user key files' }
    $fingerprint = $certs.rsa.GetCertHashString([HashAlgorithmName]::SHA256)
    foreach ($cert in $store.Certificates) {
        try {
            if ($cert.GetCertHashString([HashAlgorithmName]::SHA256) -ceq $fingerprint) {
                [TrialUsage]::Set($cert, '1.3.6.1.5.5.7.3.1') # Server authentication only
                [File]::WriteAllText("$dir/cng-restricted", '')
                while (-not (Test-Path -LiteralPath "$dir/cng-checked")) {
                    if ($trial.WaitForExit(100)) { throw 'The signing test ended before the removal check' }
                }
                [TrialUsage]::Set($cert, '1.3.6.1.5.5.7.3.4') # Mail
                [File]::WriteAllText("$dir/cng-restored", '')
                while (-not (Test-Path -LiteralPath "$dir/cng-reselected")) {
                    if ($trial.WaitForExit(100)) { throw 'The signing test ended before the archive check' }
                }
                $cert.Archived = $true
            }
        } finally { $cert.Dispose() }
    }
    if ("$fingerprint True" -cnotin (Get-PersonalInventory)) { throw 'The signing certificate was not archived' }
    $store.Remove($certs.ec)
    $before = Get-InventorySnapshot
    [File]::WriteAllText("$dir/cng-changed", '')
    if (-not $trial.WaitForExit(90000) -or $trial.ExitCode -ne 0) { throw 'The signing test failed' }
    if ($before -cne (Get-InventorySnapshot)) { throw 'Signing changed a remaining identity' }
} finally {
    try {
        if ($trial) {
            if (-not $trial.HasExited) { $trial.Kill($true); $trial.WaitForExit() }
            $trial.Dispose()
        }
        foreach ($cert in $certs.Values) {
            $store.Remove($cert)
            $cert.Dispose()
        }
    } finally {
        $store.Dispose()
        foreach ($key in $keys.Values) { $key.Delete() }
    }
    if ($initial -cne (Get-InventorySnapshot)) { throw 'The initial inventory was not restored' }
    Write-Output 'Signing certificate and user key inventories restored.'
}
