# action.yml describes the variables VERIFY_*.
$ErrorActionPreference = 'Stop'
$types = '.exe', '.dll', '.ps1', '.psm1', '.psd1'

function Add-Trust($certificate) {
    $store = [Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
    $store.Open('ReadWrite')
    $store.Add($certificate)
    $store.Close()
}

function Find-Fault($signature, $publisher) {
    if ($signature.Status -ne 'Valid') { return "$($signature.Status): $($signature.StatusMessage)" }
    # A new certificate after a renewal has the same subject, so older files of ours stay good.
    $subject = $signature.SignerCertificate.Subject
    if ($subject -ne $publisher -and $subject -notlike '*, O=Microsoft Corporation, *') { return "the publisher is $subject" }
    if (-not $signature.TimeStamperCertificate) { return 'it has no timestamp' }
}

$certificate = [Security.Cryptography.X509Certificates.X509Certificate2]::CreateFromPem($env:VERIFY_CERTIFICATE)
if ($env:VERIFY_TRUST -eq 'true') { Add-Trust $certificate }
$places = $env:VERIFY_FILES -split "`n" | ForEach-Object Trim | Where-Object { $_ }
$files = Get-ChildItem -LiteralPath $places -File -Recurse -Force | Where-Object { $_.Extension -in $types }
$own = 0
$faults = foreach ($file in $files) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
    $fault = Find-Fault $signature $certificate.Subject
    if ($fault) { "$($file.FullName): $fault" }
    elseif ($signature.SignerCertificate.Subject -eq $certificate.Subject) { $own++; Write-Host "$($file.Name): $($certificate.Subject)" }
}
if ($faults) { throw "Nothing may be published:`n$($faults -join "`n")" }
if (-not $own) { throw "Nothing may be published: no file has the publisher $($certificate.Subject)" }
Write-Host "$(@($files).Count) files have a valid signature, $own of them from $($certificate.Subject)."
